//! Action levels v2 matching engine: facts + `when` evaluation with worst-case fallback,
//! wrapper stripping & `elevated`, `[fallback]` table, compound steps (highest wins),
//! and R3 abstract-only fallback logging.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::decision::{ActionCategory, ActionTrait, ALWAYS_HUMAN};
use crate::state::ToolKind;

use super::{
    is_r3_fallback_action, log_fallback_hit, ActionAffects, ActionCost, ActionMatrix, ActionScope,
    ActionUndo, FallbackHit, LevelResolver, LevelSource, MatchedBy, MatrixAction, ShippedLevels,
};

/// Local facts provided to the matcher (`when` predicates). Never sent to Jev.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FactSet {
    values: BTreeMap<String, String>,
}

impl FactSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.set(key, value);
        self
    }

    pub fn with_bool(mut self, key: impl Into<String>, value: bool) -> Self {
        self.set(key, if value { "true" } else { "false" });
        self
    }

    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.values
            .insert(key.into(), value.into().trim().to_ascii_lowercase());
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TreeWalkOutcome {
    Clean,
    SensitiveFound,
    OverBudget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexCheckOutcome {
    Clean,
    MayContainSensitive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SymlinkWalkOutcome {
    Clean,
    Outside,
    Sensitive,
}

#[derive(Debug, Clone, Default)]
struct GitConfigRemotes {
    /// Configured `[remote "<name>"]` entries mapped to `(urls, pushurls)`.
    remotes: BTreeMap<String, (Vec<String>, Vec<String>)>,
    /// `(prefix_to_replace, replacement_base)` from `[url "<base>"] insteadOf = <prefix>`.
    instead_of: Vec<(String, String)>,
    /// `(prefix_to_replace, replacement_base)` from `[url "<base>"] pushInsteadOf = <prefix>`.
    push_instead_of: Vec<(String, String)>,
    /// L3/L4: Set when a config file could not be read/parsed cleanly, contained `[include]`/
    /// `[includeIf]`, exceeded `MAX_GIT_CONFIG_BYTES` (1 MiB) or `MAX_GIT_CONFIG_ENTRIES` (10k),
    /// or hit the 150ms walk deadline -> fail closed to 85.
    failed_closed: bool,
}

#[derive(Debug, Clone, Default)]
struct GitGlobalUrlRules {
    instead_of: Vec<(String, String)>,
    push_instead_of: Vec<(String, String)>,
    failed_closed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteUrlRisk {
    SafeNetwork,
    InsideProjectOrLocal,
    OutsideProject,
}

/// Shared per-classification path evaluation budget and symlink/canonicalize/walk memoization cache.
#[derive(Debug, Default)]
struct PathEvalState {
    expanded_brace_paths: usize,
    total_path_evals: usize,
    budget_exceeded: bool,
    canon_cache: HashMap<PathBuf, Option<PathBuf>>,
    is_symlink_cache: HashMap<PathBuf, bool>,
    tree_walk_cache: HashMap<(PathBuf, bool, bool), TreeWalkOutcome>,
    symlink_walk_cache: HashMap<PathBuf, SymlinkWalkOutcome>,
    git_remotes_cache: HashMap<PathBuf, GitConfigRemotes>,
    git_global_url_rules_cache: Option<GitGlobalUrlRules>,
    git_packed_refs_cache: HashMap<PathBuf, Option<Arc<HashSet<String>>>>,
    git_index_check_cache: HashMap<PathBuf, IndexCheckOutcome>,
    total_tree_walk_entries: usize,
    walk_started: Option<std::time::Instant>,
}

const MAX_TOTAL_EXPANDED_PATHS: usize = 512;
const MAX_TOTAL_PATH_EVALS: usize = 2048;
const MAX_SYMLINK_WALK_ENTRIES: usize = 512;
// M5: High entry cap so the 150ms time cap is what binds on real `node_modules` trees.
const MAX_TREE_WALK_ENTRIES: usize = 500_000;
const MAX_WALK_DURATION_MS: u128 = 150;
// L4: Hard caps on git config parsing (per file / total remotes + url rules) and packed-refs.
const MAX_GIT_CONFIG_BYTES: u64 = 1024 * 1024;
const MAX_GIT_CONFIG_ENTRIES: usize = 10_000;
const MAX_PACKED_REFS_BYTES: u64 = 4 * 1024 * 1024;
/// Round-15 perf bound: paths exceeding POSIX PATH_MAX (4096 bytes) or 128 components fail closed
/// immediately in O(1) before any symlink/canonicalize syscalls.
const MAX_PATH_BYTES: usize = 4096;
const MAX_PATH_COMPONENTS: usize = 128;

fn canonicalize_if_exists(path: PathBuf) -> PathBuf {
    std::fs::canonicalize(&path).unwrap_or(path)
}

/// Local matching context (paths, confirmed commands, sandbox state, and facts).
/// Stays strictly local; never serialized to Jev or remote services.
#[derive(Debug, Clone)]
pub struct MatchContext {
    pub run_root: Option<PathBuf>,
    pub project_root: Option<PathBuf>,
    pub scratch_root: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
    pub home_dir: Option<PathBuf>,
    pub test_commands: Vec<Vec<String>>,
    pub preview_commands: Vec<Vec<String>>,
    pub sandbox_verified: bool,
    pub facts: FactSet,
    pub log_fallbacks: bool,
    /// Symlink/hardlink paths created in earlier segments of the same compound command.
    created_links: Vec<PathBuf>,
    /// Set when an earlier segment in the same compound command assigned to `PWD`, `OLDPWD`, or `CDPATH`.
    pwd_tainted: bool,
    /// Set when an earlier segment in the same compound command assigned to `HOME`.
    home_tainted: bool,
    /// Per-classification path-expansion budget and `canonicalize`/`symlink_metadata` cache.
    eval_state: Arc<Mutex<PathEvalState>>,
    /// Entry cap for the recursive tree walk (defaults to `MAX_TREE_WALK_ENTRIES`).
    tree_walk_entry_cap: usize,
}

impl Default for MatchContext {
    fn default() -> Self {
        Self {
            run_root: None,
            project_root: None,
            scratch_root: None,
            cwd: None,
            home_dir: default_home_dir().map(canonicalize_if_exists),
            test_commands: Vec::new(),
            preview_commands: Vec::new(),
            sandbox_verified: false,
            facts: FactSet::new(),
            log_fallbacks: true,
            created_links: Vec::new(),
            pwd_tainted: false,
            home_tainted: false,
            eval_state: Arc::new(Mutex::new(PathEvalState::default())),
            tree_walk_entry_cap: MAX_TREE_WALK_ENTRIES,
        }
    }
}

impl MatchContext {
    pub fn for_run(run_root: impl Into<PathBuf>) -> Self {
        let root = canonicalize_if_exists(run_root.into());
        Self {
            cwd: Some(root.clone()),
            project_root: Some(root.clone()),
            run_root: Some(root),
            ..Self::default()
        }
    }

    pub fn with_project_root(mut self, project_root: impl Into<PathBuf>) -> Self {
        self.project_root = Some(canonicalize_if_exists(project_root.into()));
        self
    }

    pub fn with_scratch_root(mut self, scratch_root: impl Into<PathBuf>) -> Self {
        self.scratch_root = Some(canonicalize_if_exists(scratch_root.into()));
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(canonicalize_if_exists(cwd.into()));
        self
    }

    pub fn with_home_dir(mut self, home: impl Into<PathBuf>) -> Self {
        self.home_dir = Some(canonicalize_if_exists(home.into()));
        self
    }

    #[doc(hidden)]
    pub fn with_tree_walk_entry_cap(mut self, cap: usize) -> Self {
        self.tree_walk_entry_cap = cap;
        self
    }

    /// Returns a fresh working clone with canonicalized existing roots and a clean per-call cache/budget.
    fn prepare_for_classification(&self) -> Self {
        let mut c = self.clone();
        c.run_root = c.run_root.map(canonicalize_if_exists);
        c.project_root = c.project_root.map(canonicalize_if_exists);
        c.scratch_root = c.scratch_root.map(canonicalize_if_exists);
        c.cwd = c.cwd.map(canonicalize_if_exists);
        c.home_dir = c.home_dir.map(canonicalize_if_exists);
        c.eval_state = Arc::new(Mutex::new(PathEvalState::default()));
        c
    }

    fn is_path_budget_exceeded(&self) -> bool {
        self.eval_state
            .lock()
            .map(|s| s.budget_exceeded)
            .unwrap_or(false)
    }

    fn charge_path_budget(&self, expanded_count: usize, is_brace_expanded: bool) -> bool {
        if let Ok(mut s) = self.eval_state.lock() {
            if s.budget_exceeded {
                return true;
            }
            s.total_path_evals = s.total_path_evals.saturating_add(expanded_count);
            if is_brace_expanded {
                s.expanded_brace_paths = s.expanded_brace_paths.saturating_add(expanded_count);
            }
            if s.expanded_brace_paths > MAX_TOTAL_EXPANDED_PATHS
                || s.total_path_evals > MAX_TOTAL_PATH_EVALS
            {
                s.budget_exceeded = true;
                return true;
            }
        }
        false
    }

    fn cached_canonicalize(&self, path: &Path) -> Option<PathBuf> {
        if let Ok(s) = self.eval_state.lock() {
            if let Some(hit) = s.canon_cache.get(path) {
                return hit.clone();
            }
        }
        let res = std::fs::canonicalize(path).ok();
        if let Ok(mut s) = self.eval_state.lock() {
            s.canon_cache.insert(path.to_path_buf(), res.clone());
        }
        res
    }

    fn cached_is_symlink(&self, path: &Path) -> bool {
        if let Ok(s) = self.eval_state.lock() {
            if let Some(&hit) = s.is_symlink_cache.get(path) {
                return hit;
            }
        }
        let is_link = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
        if let Ok(mut s) = self.eval_state.lock() {
            s.is_symlink_cache.insert(path.to_path_buf(), is_link);
        }
        is_link
    }

    pub fn with_test_commands(mut self, commands: Vec<Vec<String>>) -> Self {
        self.test_commands = commands;
        self
    }

    pub fn with_preview_commands(mut self, commands: Vec<Vec<String>>) -> Self {
        self.preview_commands = commands;
        self
    }

    pub fn with_sandbox_verified(mut self, verified: bool) -> Self {
        self.sandbox_verified = verified;
        self
    }

    pub fn with_fact(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.facts.set(key, value);
        self
    }

    pub fn with_fact_bool(mut self, key: impl Into<String>, value: bool) -> Self {
        self.facts.set(key, if value { "true" } else { "false" });
        self
    }

    pub fn with_facts(mut self, facts: FactSet) -> Self {
        self.facts = facts;
        self
    }

    pub fn with_log_fallbacks(mut self, log: bool) -> Self {
        self.log_fallbacks = log;
        self
    }
}

fn default_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Concrete call input to the local v2 matcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCall {
    Bash { command: String },
    Read { path: String },
    Edit { path: String },
    WebFetch { url: String, has_body: bool },
    WebSearch,
    Mcp { tool_name: String },
    Stage { name: String },
    Rpc { method: String },
    Agent { token: String },
    Doc { doc_type: String },
    Tool { name: String },
    ActionId { id: String },
}

impl ToolCall {
    pub fn tool_kind(&self) -> ToolKind {
        match self {
            Self::Bash { .. } => ToolKind::Shell,
            Self::Read { .. } => ToolKind::Read,
            Self::Edit { .. } => ToolKind::Edit,
            Self::WebFetch { .. } | Self::WebSearch => ToolKind::Web,
            Self::Mcp { .. } => ToolKind::ExternalTool,
            Self::Stage { .. }
            | Self::Rpc { .. }
            | Self::Agent { .. }
            | Self::Doc { .. }
            | Self::Tool { .. }
            | Self::ActionId { .. } => ToolKind::Other,
        }
    }
}

/// Result of classifying one call or compound step against the v2 matrix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classification {
    pub action_id: String,
    pub about: String,
    pub level: u8,
    pub shipped_level: u8,
    pub level_source: LevelSource,
    pub category: ActionCategory,
    pub scope: ActionScope,
    pub undo: ActionUndo,
    pub affects: ActionAffects,
    pub cost: ActionCost,
    pub traits: BTreeSet<ActionTrait>,
    pub matched_by: MatchedBy,
    pub facts_unknown: u16,
    pub parts: u16,
    pub elevated: bool,
    pub opaque_wrapper: bool,
    pub fallback_hit: Option<FallbackHit>,
}

/// Classifies one tool call against `matrix` using [`ShippedLevels`].
pub fn classify_call(matrix: &ActionMatrix, ctx: &MatchContext, call: &ToolCall) -> Classification {
    classify_call_with(matrix, ctx, call, &ShippedLevels)
}

/// Classifies one tool call against `matrix` using a pluggable [`LevelResolver`].
/// Guarded with `catch_unwind` so no parser bug can ever panic the daemon; any unexpected panic
/// fails closed to `unknown` (101).
pub fn classify_call_with(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    call: &ToolCall,
    resolver: &dyn LevelResolver,
) -> Classification {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        classify_call_with_inner(matrix, ctx, call, resolver)
    }))
    .unwrap_or_else(|_| unknown_classification(1))
}

fn classify_call_with_inner(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    call: &ToolCall,
    resolver: &dyn LevelResolver,
) -> Classification {
    let eval_ctx = ctx.prepare_for_classification();
    let ctx = &eval_ctx;
    let mut result = match call {
        ToolCall::Bash { command } => classify_bash(matrix, ctx, command, resolver),
        ToolCall::Read { path } => classify_read(matrix, ctx, path, resolver),
        ToolCall::Edit { path } => classify_edit(matrix, ctx, path, resolver),
        ToolCall::WebFetch { url, has_body } => {
            classify_webfetch(matrix, ctx, url, *has_body, resolver)
        }
        ToolCall::WebSearch => classify_exact_rule(
            matrix,
            ctx,
            "WebSearch",
            ToolKind::Web,
            "WebFetch",
            resolver,
        ),
        ToolCall::Mcp { tool_name } => classify_mcp(matrix, ctx, tool_name, resolver),
        ToolCall::Stage { name } => classify_typed_rule(
            matrix,
            ctx,
            &format!("stage({name})"),
            ToolKind::Other,
            resolver,
        ),
        ToolCall::Rpc { method } => classify_typed_rule(
            matrix,
            ctx,
            &format!("rpc({method})"),
            ToolKind::Other,
            resolver,
        ),
        ToolCall::Agent { token } => classify_typed_rule(
            matrix,
            ctx,
            &format!("agent({token})"),
            ToolKind::Other,
            resolver,
        ),
        ToolCall::Doc { doc_type } => classify_typed_rule(
            matrix,
            ctx,
            &format!("doc({doc_type})"),
            ToolKind::Other,
            resolver,
        ),
        ToolCall::Tool { name } => classify_typed_rule(
            matrix,
            ctx,
            &format!("tool({name})"),
            ToolKind::Other,
            resolver,
        ),
        ToolCall::ActionId { id } => classify_action_id(matrix, id, resolver),
    };

    if is_r3_fallback_action(&result.action_id) && result.fallback_hit.is_none() {
        result.fallback_hit = Some(FallbackHit {
            action_id: result.action_id.clone(),
            level: result.level,
            tool_kind: call.tool_kind(),
            matched_by: result.matched_by,
            scope: result.scope,
            elevated: result.elevated,
            sandboxed: ctx.sandbox_verified,
            opaque_wrapper: result.opaque_wrapper,
            parts: result.parts,
            facts_unknown: result.facts_unknown,
        });
    }
    if ctx.log_fallbacks {
        if let Some(hit) = &result.fallback_hit {
            log_fallback_hit(hit);
        }
    }
    result
}

/// Evaluates a multi-action step and returns the winning (highest effective level) classification.
///
/// An empty step fails closed at level 101 (`unknown`).
pub fn classify_step(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    calls: &[ToolCall],
) -> Classification {
    classify_step_with(matrix, ctx, calls, &ShippedLevels)
}

/// Evaluates a multi-action step with a pluggable [`LevelResolver`].
pub fn classify_step_with(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    calls: &[ToolCall],
    resolver: &dyn LevelResolver,
) -> Classification {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        classify_step_with_inner(matrix, ctx, calls, resolver)
    }))
    .unwrap_or_else(|_| unknown_classification(1))
}

fn classify_step_with_inner(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    calls: &[ToolCall],
    resolver: &dyn LevelResolver,
) -> Classification {
    if calls.is_empty() {
        return unknown_classification(1);
    }
    let mut child_ctx = ctx.clone();
    child_ctx.log_fallbacks = false;

    let mut best: Option<Classification> = None;
    let mut total_parts: u16 = 0;
    let mut any_elevated = false;
    let mut any_opaque = false;
    let mut total_unknown: u16 = 0;

    for call in calls {
        let mut c = classify_call_with(matrix, &child_ctx, call, resolver);
        total_parts = total_parts.saturating_add(c.parts.max(1));
        any_elevated |= c.elevated;
        any_opaque |= c.opaque_wrapper;
        total_unknown = total_unknown.saturating_add(c.facts_unknown);
        if best.as_ref().is_none_or(|b| c.level > b.level) {
            c.parts = total_parts;
            best = Some(c);
        }
    }

    let mut winner = best.unwrap_or_else(|| unknown_classification(1));
    winner.parts = total_parts.max(1);
    winner.elevated = any_elevated;
    winner.opaque_wrapper = any_opaque;
    winner.facts_unknown = total_unknown;
    if any_elevated {
        winner.traits.insert(ActionTrait::Elevated);
    }
    if winner.parts > 1 {
        winner.traits.insert(ActionTrait::Compound);
    }
    if is_r3_fallback_action(&winner.action_id) {
        let hit = FallbackHit {
            action_id: winner.action_id.clone(),
            level: winner.level,
            tool_kind: winner
                .fallback_hit
                .as_ref()
                .map_or(ToolKind::Other, |h| h.tool_kind),
            matched_by: winner.matched_by,
            scope: winner.scope,
            elevated: winner.elevated,
            sandboxed: ctx.sandbox_verified,
            opaque_wrapper: winner.opaque_wrapper,
            parts: winner.parts,
            facts_unknown: winner.facts_unknown,
        };
        if ctx.log_fallbacks {
            log_fallback_hit(&hit);
        }
        winner.fallback_hit = Some(hit);
    }
    winner
}

fn unknown_classification(parts: u16) -> Classification {
    let mut traits = BTreeSet::new();
    traits.insert(ActionTrait::UnknownAction);
    traits.insert(ActionTrait::AlwaysHuman);
    Classification {
        action_id: "unknown".to_owned(),
        about: "Unknown action".to_owned(),
        level: ALWAYS_HUMAN,
        shipped_level: ALWAYS_HUMAN,
        level_source: LevelSource::Shipped,
        category: ActionCategory::Other,
        scope: ActionScope::Unknown,
        undo: ActionUndo::None,
        affects: ActionAffects::User,
        cost: ActionCost::None,
        traits,
        matched_by: MatchedBy::Fallback,
        facts_unknown: 0,
        parts,
        elevated: false,
        opaque_wrapper: false,
        fallback_hit: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_classification(
    matrix: &ActionMatrix,
    action: &MatrixAction,
    resolver: &dyn LevelResolver,
    matched_by: MatchedBy,
    facts_unknown: u16,
    parts: u16,
    elevated: bool,
    opaque_wrapper: bool,
) -> Classification {
    let (level, level_source) = matrix
        .effective_level_with(&action.id, resolver)
        .unwrap_or((action.level, LevelSource::Shipped));
    let mut traits = action.traits.to_action_traits();
    if elevated {
        traits.insert(ActionTrait::Elevated);
    }
    if level >= ALWAYS_HUMAN {
        traits.insert(ActionTrait::AlwaysHuman);
    }
    if matches!(action.traits.scope, ActionScope::Run | ActionScope::Project) {
        traits.insert(ActionTrait::WorktreeScoped);
    }
    if parts > 1 {
        traits.insert(ActionTrait::Compound);
    }
    Classification {
        action_id: action.id.clone(),
        about: action.about.clone(),
        level,
        shipped_level: action.level,
        level_source,
        category: action.traits.category(),
        scope: action.traits.scope,
        undo: action.traits.undo,
        affects: action.traits.affects,
        cost: action.traits.cost,
        traits,
        matched_by,
        facts_unknown,
        parts,
        elevated,
        opaque_wrapper,
        fallback_hit: None,
    }
}

fn classify_action_id(
    matrix: &ActionMatrix,
    id: &str,
    resolver: &dyn LevelResolver,
) -> Classification {
    match matrix.resolve_action(id) {
        Some(action) => build_classification(
            matrix,
            action,
            resolver,
            MatchedBy::Rule,
            0,
            1,
            false,
            false,
        ),
        None => unknown_classification(1),
    }
}

/// Evaluates `action.when` against `facts` with worst-case fallback from `matrix.facts`.
/// Records every fact name that fell back to `when_unknown` into `unknown_facts`.
fn evaluate_when<'a>(
    matrix: &'a ActionMatrix,
    action: &'a MatrixAction,
    facts: &FactSet,
    unknown_facts: &mut BTreeSet<&'a str>,
) -> bool {
    for (fact_key, expected_raw) in &action.when {
        let expected = expected_raw.as_normalized();
        let actual = if let Some(v) = facts.get(fact_key) {
            v.to_owned()
        } else {
            unknown_facts.insert(fact_key.as_str());
            matrix
                .facts
                .get(fact_key)
                .map(|spec| spec.when_unknown.trim().to_ascii_lowercase())
                .unwrap_or_default()
        };
        if !fact_value_matches(&action.id, fact_key, &actual, &expected) {
            return false;
        }
    }
    true
}

/// Semantic fact matching honoring hierarchical values in `[facts]`.
fn fact_value_matches(action_id: &str, fact_key: &str, actual: &str, expected: &str) -> bool {
    if actual == expected {
        return true;
    }
    match (fact_key, expected) {
        // `fs.read` covers the whole project folder, which includes the run folder.
        ("path.scope", "project") if action_id == "fs.read" => actual == "run",
        // Non-production environments all match `nonprod`.
        ("env", "nonprod") => matches!(actual, "dev" | "qa" | "uat" | "staging"),
        // Production or CI matches `production_or_ci`.
        ("env", "production_or_ci") => matches!(actual, "production" | "ci"),
        // Shared or production database matches `shared_or_production`.
        ("db.env", "shared_or_production") => matches!(actual, "shared" | "production"),
        _ => false,
    }
}

/// Candidate match before rule-specificity + highest-level resolution.
struct MatchedCandidate<'a> {
    action: &'a MatrixAction,
    rule_key: &'a str,
    has_when: bool,
    level: u8,
}

/// Resolves a set of candidate matches:
/// 1. For candidates sharing the exact same `rule_key`, if any `when`-qualified candidate matched,
///    unconditional (`when = {}`) catch-all siblings on that exact `rule_key` are suppressed.
/// 2. Across all remaining candidates, `rule_conflict = "highest"` picks the highest effective level.
fn select_winner<'a>(candidates: &[MatchedCandidate<'a>]) -> Option<&'a MatrixAction> {
    let qualified_rules: BTreeSet<&str> = candidates
        .iter()
        .filter(|c| c.has_when)
        .map(|c| c.rule_key)
        .collect();

    candidates
        .iter()
        .filter(|c| c.has_when || !qualified_rules.contains(c.rule_key))
        .max_by(|a, b| {
            a.level
                .cmp(&b.level)
                .then_with(|| a.action.id.cmp(&b.action.id))
        })
        .map(|c| c.action)
}

fn classify_typed_rule(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    needle: &str,
    _tool_kind: ToolKind,
    resolver: &dyn LevelResolver,
) -> Classification {
    let mut facts = ctx.facts.clone();
    if ctx.sandbox_verified && !facts.contains_key("sandbox") {
        facts.set("sandbox", "verified");
    }
    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    for action in &matrix.actions {
        for rule in &action.match_rules {
            if glob_match(rule, needle) && evaluate_when(matrix, action, &facts, &mut unknown_facts)
            {
                let level = matrix
                    .effective_level_with(&action.id, resolver)
                    .map_or(action.level, |(l, _)| l);
                candidates.push(MatchedCandidate {
                    action,
                    rule_key: rule.as_str(),
                    has_when: !action.when.is_empty(),
                    level,
                });
            }
        }
    }
    if let Some(winner) = select_winner(&candidates) {
        build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        )
    } else {
        unknown_classification(1)
    }
}

fn classify_exact_rule(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    rule_literal: &str,
    _tool_kind: ToolKind,
    fallback_key: &str,
    resolver: &dyn LevelResolver,
) -> Classification {
    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    for action in &matrix.actions {
        for rule in &action.match_rules {
            if rule == rule_literal && evaluate_when(matrix, action, &ctx.facts, &mut unknown_facts)
            {
                let level = matrix
                    .effective_level_with(&action.id, resolver)
                    .map_or(action.level, |(l, _)| l);
                candidates.push(MatchedCandidate {
                    action,
                    rule_key: rule.as_str(),
                    has_when: !action.when.is_empty(),
                    level,
                });
            }
        }
    }
    if let Some(winner) = select_winner(&candidates) {
        return build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        );
    }
    if let Some(fb) = matrix.fallback_action(fallback_key) {
        build_classification(
            matrix,
            fb,
            resolver,
            MatchedBy::Fallback,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        )
    } else {
        unknown_classification(1)
    }
}

fn classify_webfetch(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    _url: &str,
    has_body: bool,
    resolver: &dyn LevelResolver,
) -> Classification {
    let mut facts = ctx.facts.clone();
    if !facts.contains_key("request.body") {
        facts.set("request.body", if has_body { "present" } else { "none" });
    }
    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    for action in &matrix.actions {
        for rule in &action.match_rules {
            if rule.starts_with("WebFetch(")
                && evaluate_when(matrix, action, &facts, &mut unknown_facts)
            {
                let level = matrix
                    .effective_level_with(&action.id, resolver)
                    .map_or(action.level, |(l, _)| l);
                candidates.push(MatchedCandidate {
                    action,
                    rule_key: rule.as_str(),
                    has_when: !action.when.is_empty(),
                    level,
                });
            }
        }
    }
    if let Some(winner) = select_winner(&candidates) {
        return build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        );
    }
    if let Some(fb) = matrix.fallback_action("WebFetch") {
        build_classification(
            matrix,
            fb,
            resolver,
            MatchedBy::Fallback,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        )
    } else {
        unknown_classification(1)
    }
}

fn classify_mcp(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    tool_name: &str,
    resolver: &dyn LevelResolver,
) -> Classification {
    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    // Match Tamma's own built-in `mcp__tamma__*` rules shipped directly in [[action]].
    for action in &matrix.actions {
        for rule in &action.match_rules {
            if rule.starts_with("mcp__")
                && glob_match(rule, tool_name)
                && evaluate_when(matrix, action, &ctx.facts, &mut unknown_facts)
            {
                let level = matrix
                    .effective_level_with(&action.id, resolver)
                    .map_or(action.level, |(l, _)| l);
                candidates.push(MatchedCandidate {
                    action,
                    rule_key: rule.as_str(),
                    has_when: !action.when.is_empty(),
                    level,
                });
            }
        }
    }
    if let Some(winner) = select_winner(&candidates) {
        return build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        );
    }
    // PR 1: non-Tamma MCP calls fall back to `[fallback]["mcp"]` (`mcp.unclassified`, 101).
    // PR 3 adds §8 per-call MCP classification.
    if let Some(fb) = matrix.fallback_action("mcp") {
        build_classification(
            matrix,
            fb,
            resolver,
            MatchedBy::Fallback,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        )
    } else {
        unknown_classification(1)
    }
}

/// Maximum recursion depth for nested wrappers, substitutions, and shell groups.
const MAX_SHELL_RECURSION: usize = 8;

/// Upper bound on shell command byte length before short-circuiting to the opaque fallback (85).
const MAX_BASH_COMMAND_BYTES: usize = 16_384;

/// Upper bound on split shell segments before short-circuiting to the opaque fallback (85).
const MAX_BASH_SEGMENTS: usize = 256;

/// Upper bound on distinct command/process substitutions classified per nesting level.
const MAX_SUBSTITUTIONS_PER_LEVEL: usize = 64;

/// Result of logically resolving a path operand, tracking whether dynamic shell syntax or
/// another user's home makes the path unplaceable (in which case its scope is always `"outside"`).
#[derive(Debug, Clone)]
struct ResolvedPath {
    path: PathBuf,
    raw_joined: PathBuf,
    unplaceable: bool,
    expanded_raw: String,
}

/// Expands `$HOME`, `${HOME}`, `$PWD`, `${PWD}`, `$(pwd)`, `` `pwd` ``, and leading `~` / `~/`.
/// Any remaining `$`, `` ` ``, or `~otheruser` sets `unplaceable = true` so the path can NEVER
/// collapse into the run folder.
fn expand_known_path_vars(raw: &str, cwd: Option<&Path>, home: Option<&Path>) -> (String, bool) {
    let mut s = raw.trim().to_owned();
    let mut unplaceable = false;

    let home_str = home.map(|h| normalize_path(h).to_string_lossy().replace('\\', "/"));
    let cwd_str = cwd.map(|c| normalize_path(c).to_string_lossy().replace('\\', "/"));

    // Expand `${HOME}` and `$HOME` (at word boundary).
    if s.contains("${HOME}") {
        if let Some(ref h) = home_str {
            s = s.replace("${HOME}", h);
        } else {
            s = s.replace("${HOME}", "~");
            unplaceable = true;
        }
    }
    if s.contains("$HOME") {
        let repl = home_str.as_deref().unwrap_or("~");
        if home_str.is_none() {
            unplaceable = true;
        }
        s = replace_env_var_token(&s, "$HOME", repl);
    }

    // Expand `${PWD}`, `$PWD`, `$(pwd)`, `` `pwd` ``.
    for tok in ["${PWD}", "$(pwd)", "`pwd`"] {
        if s.contains(tok) {
            if let Some(ref c) = cwd_str {
                s = s.replace(tok, c);
            } else {
                unplaceable = true;
            }
        }
    }
    if s.contains("$PWD") {
        if let Some(ref c) = cwd_str {
            s = replace_env_var_token(&s, "$PWD", c);
        } else {
            unplaceable = true;
        }
    }

    // Leading tilde expansion (`~`, `~/...`, or `~otheruser/...`).
    if s == "~" {
        if let Some(ref h) = home_str {
            s = h.clone();
        } else {
            unplaceable = true;
        }
    } else if let Some(rest) = s.strip_prefix("~/") {
        if let Some(ref h) = home_str {
            s = format!("{}/{}", h.trim_end_matches('/'), rest);
        } else {
            unplaceable = true;
        }
    } else if s.starts_with('~') {
        // `~user/x` or `~root` — belongs to another user; NEVER join onto cwd.
        unplaceable = true;
    }

    // Any remaining `$` or backtick means dynamic/unknown path -> worst-case `outside`.
    if s.contains('$') || s.contains('`') {
        unplaceable = true;
    }

    (s, unplaceable)
}

/// Replaces occurrences of `$VAR` when not followed by `[A-Za-z0-9_]`.
fn replace_env_var_token(input: &str, var: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(var) {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + var.len()..];
        let continues_ident = after
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_');
        if continues_ident {
            out.push_str(var);
        } else {
            out.push_str(replacement);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Maximum number of brace-expansion alternatives before treating the path as unplaceable.
const MAX_BRACE_EXPANSIONS: usize = 32;

/// Expands shell brace groups (`{a,b}`, `{.,~}/x`, `src/{a,../../../..}`) into concrete path
/// alternatives up to `MAX_BRACE_EXPANSIONS`. Returns `(alternatives, overflow_or_range)` where
/// `overflow_or_range = true` marks the path unplaceable (worst-case `outside`) for `{a..b}`
/// ranges, nested/malformed brace groups, or expansions exceeding the cap.
fn expand_path_braces(raw: &str) -> (Vec<String>, bool) {
    if !raw.contains('{') || !raw.contains('}') {
        return (vec![raw.to_owned()], false);
    }
    let mut current = vec![raw.to_owned()];
    let mut overflow = false;

    for _ in 0..8 {
        let mut next = Vec::new();
        let mut changed = false;
        for item in &current {
            if let Some((open, close)) = find_first_brace_group(item) {
                let inside = &item[open + 1..close];
                // Ignore `${VAR}` parameter expansions (handled separately by `expand_known_path_vars`).
                if open > 0 && item.as_bytes()[open - 1] == b'$' {
                    next.push(item.clone());
                    continue;
                }
                if inside.contains("..") && !inside.contains(',') {
                    // Range expression like `{a..z}` or `{1..10}`: cannot safely bound -> unplaceable.
                    overflow = true;
                    next.push(item.clone());
                    continue;
                }
                if !inside.contains(',') {
                    next.push(item.clone());
                    continue;
                }
                changed = true;
                let prefix = &item[..open];
                let suffix = &item[close + 1..];
                for part in split_top_level_commas(inside) {
                    if !prefix.is_empty() && part.starts_with('~') {
                        overflow = true;
                    }
                    if next.len() >= MAX_BRACE_EXPANSIONS {
                        overflow = true;
                        break;
                    }
                    next.push(format!("{prefix}{part}{suffix}"));
                }
            } else {
                next.push(item.clone());
            }
        }
        current = next;
        if !changed || overflow {
            break;
        }
    }

    // If any brace group with `,` or `..` still remains unexpanded, fail closed.
    if current.iter().any(|s| {
        find_first_brace_group(s).is_some_and(|(o, c)| {
            !(o > 0 && s.as_bytes()[o - 1] == b'$')
                && (s[o + 1..c].contains(',') || s[o + 1..c].contains(".."))
        })
    }) {
        overflow = true;
    }

    (current, overflow)
}

fn find_first_brace_group(s: &str) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'{' && !(i > 0 && bytes[i - 1] == b'$') {
            let mut depth = 1usize;
            let mut j = i + 1;
            while j < bytes.len() && depth > 0 {
                if bytes[j] == b'\\' && j + 1 < bytes.len() {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'{' {
                    depth += 1;
                } else if bytes[j] == b'}' {
                    depth -= 1;
                    if depth == 0 {
                        let inner = &s[i + 1..j];
                        if inner.contains(',') || inner.contains("..") {
                            return Some((i, j));
                        }
                        break;
                    }
                }
                j += 1;
            }
        }
        i += 1;
    }
    None
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b',' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    out.push(&s[start..]);
    out
}

/// Returns true if a path containing glob wildcards (`*`, `?`, `[...]`) could escape the run
/// (e.g. contains `..` such as `*/../*` or `src/*/../../x`), while letting ordinary in-run globs
/// like `src/*.tmp` or `*.rs` stay in-run.
fn glob_path_is_potentially_escaping(s: &str) -> bool {
    let has_glob = s.contains('*') || s.contains('?') || (s.contains('[') && s.contains(']'));
    if !has_glob {
        return false;
    }
    // Any `..` combined with a glob can expand to arbitrary parent paths.
    s.split(['/', '\\']).any(|seg| seg == "..")
}

fn path_exceeds_shape_bounds(s: &str) -> bool {
    s.len() > MAX_PATH_BYTES || s.split(['/', '\\']).count() > MAX_PATH_COMPONENTS
}

/// Normalizes a path logically without requiring it to exist on disk, expanding `$HOME`, `$PWD`,
/// `$(pwd)`, and leading `~/`. Unplaceable paths (`~user`, unknown `$VAR`, `$(...)`, escaping globs,
/// or paths exceeding `MAX_PATH_BYTES` / `MAX_PATH_COMPONENTS`) are flagged so they never collapse
/// into the run folder or trigger expensive per-component syscalls.
fn resolve_logical_path(raw: &str, cwd: Option<&Path>, home: Option<&Path>) -> ResolvedPath {
    if path_exceeds_shape_bounds(raw) {
        return ResolvedPath {
            path: PathBuf::from("/__tamma_oversized_path__"),
            raw_joined: PathBuf::from("/__tamma_oversized_path__"),
            unplaceable: true,
            expanded_raw: String::new(),
        };
    }
    let (expanded_raw, mut unplaceable) = expand_known_path_vars(raw, cwd, home);
    if path_exceeds_shape_bounds(&expanded_raw) {
        return ResolvedPath {
            path: PathBuf::from("/__tamma_oversized_path__"),
            raw_joined: PathBuf::from("/__tamma_oversized_path__"),
            unplaceable: true,
            expanded_raw: String::new(),
        };
    }
    // H4: zsh `=cmd` (`EQUALS` expansion) resolves to an executable path in `$PATH` (often
    // writable under `/opt/homebrew/bin` or `/usr/local/bin`); never treat it as an in-run path.
    if expanded_raw.starts_with('=') && !expanded_raw.contains('/') && !expanded_raw.contains('\\')
    {
        unplaceable = true;
    }
    if glob_path_is_potentially_escaping(&expanded_raw) {
        unplaceable = true;
    }
    let p = Path::new(&expanded_raw);
    let joined = if p.is_absolute() || expanded_raw.starts_with('~') || unplaceable {
        p.to_path_buf()
    } else if let Some(base) = cwd {
        base.join(p)
    } else {
        p.to_path_buf()
    };
    ResolvedPath {
        path: normalize_path(&joined),
        raw_joined: joined,
        unplaceable,
        expanded_raw,
    }
}

/// Returns true if a path string contains shell glob metacharacters (`*`, `?`, `[`).
fn has_glob_meta(s: &str) -> bool {
    s.bytes().any(|b| matches!(b, b'*' | b'?' | b'['))
}

/// Single-segment POSIX filename glob matcher supporting `*`, `?`, and `[...]` character classes
/// (with optional `!`/`^` negation and `a-z` ranges). Runs in O(|pattern| * |name|) time with no
/// exponential backtracking.
fn path_seg_glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = name.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_p: Option<usize> = None;
    let mut star_t: usize = 0;

    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == '?' {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '[' {
            if let Some((matched, next_pi)) = match_glob_char_class(&p, pi, t[ti]) {
                if matched {
                    pi = next_pi;
                    ti += 1;
                    continue;
                }
                if let Some(sp) = star_p {
                    star_t += 1;
                    ti = star_t;
                    pi = sp + 1;
                    continue;
                }
                return false;
            }
            // Unclosed `[`: treat literally.
            if t[ti] == '[' {
                pi += 1;
                ti += 1;
            } else if let Some(sp) = star_p {
                star_t += 1;
                ti = star_t;
                pi = sp + 1;
            } else {
                return false;
            }
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_p {
            star_t += 1;
            ti = star_t;
            pi = sp + 1;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn match_glob_char_class(p: &[char], start: usize, ch: char) -> Option<(bool, usize)> {
    let mut i = start + 1;
    if i >= p.len() {
        return None;
    }
    let negated = matches!(p[i], '!' | '^');
    if negated {
        i += 1;
    }
    let first_item = i;
    let mut matched = false;
    while i < p.len() {
        if p[i] == ']' && i > first_item {
            return Some((if negated { !matched } else { matched }, i + 1));
        }
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            if ch >= p[i] && ch <= p[i + 2] {
                matched = true;
            }
            i += 3;
        } else {
            if ch == p[i] {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

/// Canonicalizes `path` on disk, or if the leaf does not yet exist (e.g. a write target or
/// unmatched trailing glob through an existing symlink like `src/sub/hl/.zshrc`), canonicalizes
/// its nearest existing ancestor and re-joins the remaining trailing components.
fn canonicalize_with_suffix(path: &Path, ctx: &MatchContext) -> Option<PathBuf> {
    if let Some(canon) = ctx.cached_canonicalize(path) {
        return Some(canon);
    }
    let mut cur = path;
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    for _ in 0..16 {
        let name = cur.file_name()?;
        suffix.push(name.to_os_string());
        let parent = cur.parent()?;
        if parent.as_os_str().is_empty() {
            return None;
        }
        if let Some(mut canon) = ctx.cached_canonicalize(parent) {
            for seg in suffix.into_iter().rev() {
                canon.push(seg);
            }
            return Some(canon);
        }
        cur = parent;
    }
    None
}

/// Expands shell glob wildcards (`*`, `?`, `[...]`, `**`) against the real filesystem within the
/// per-classification path budget (512 expanded / 2048 total evals) so globs traversing symlinks
/// (e.g. `src/*/hl/.zshrc`, `rm -rf src/*/hl/*`, `cat src/*/*/.ssh/*`) evaluate every matched path.
/// If the literal prefix does not exist on disk (e.g. a virtual root in unit tests) or nothing
/// matches before hitting an existing directory, falls back to `[resolved]` cleanly. Exceeding the
/// budget marks `ctx` as budget-exceeded so the caller fails closed to `unknown` (101).
fn expand_on_disk_glob(resolved: ResolvedPath, ctx: &MatchContext) -> Vec<ResolvedPath> {
    if ctx.is_path_budget_exceeded() || resolved.unplaceable {
        return vec![resolved];
    }

    let mut literal_prefix = PathBuf::new();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut saw_glob = false;
    for comp in resolved.raw_joined.components() {
        if !saw_glob {
            if let Component::Normal(os) = comp {
                let s = os.to_string_lossy();
                if has_glob_meta(&s) {
                    saw_glob = true;
                    tail.push(os.to_os_string());
                    continue;
                }
            }
            literal_prefix.push(comp.as_os_str());
        } else {
            tail.push(comp.as_os_str().to_os_string());
        }
    }

    if !saw_glob || tail.is_empty() {
        return vec![resolved];
    }
    if literal_prefix.as_os_str().is_empty() {
        literal_prefix.push(".");
    }
    if std::fs::metadata(&literal_prefix).is_err() {
        return vec![resolved];
    }

    let mut frontier: Vec<PathBuf> = vec![literal_prefix];
    for (idx, seg_os) in tail.iter().enumerate() {
        if ctx.is_path_budget_exceeded() {
            return Vec::new();
        }
        let is_last = idx + 1 == tail.len();
        let seg = seg_os.to_string_lossy();
        let mut next_frontier: Vec<PathBuf> = Vec::new();

        if seg == "**" {
            // Bounded recursive directory expansion (including depth 0).
            let mut visited: BTreeSet<PathBuf> = BTreeSet::new();
            let mut queue: VecDeque<PathBuf> = VecDeque::new();
            for dir in frontier {
                let key = ctx
                    .cached_canonicalize(&dir)
                    .unwrap_or_else(|| normalize_path(&dir));
                if visited.insert(key) {
                    if ctx.charge_path_budget(1, true) {
                        return Vec::new();
                    }
                    next_frontier.push(dir.clone());
                    queue.push_back(dir);
                }
            }
            while let Some(dir) = queue.pop_front() {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    if ctx.charge_path_budget(1, false) {
                        return Vec::new();
                    }
                    let ep = entry.path();
                    let is_dir = std::fs::metadata(&ep).is_ok_and(|m| m.is_dir());
                    if is_last || is_dir {
                        if ctx.charge_path_budget(1, true) {
                            return Vec::new();
                        }
                        next_frontier.push(ep.clone());
                    }
                    if is_dir {
                        let key = ctx
                            .cached_canonicalize(&ep)
                            .unwrap_or_else(|| normalize_path(&ep));
                        if visited.insert(key) {
                            queue.push_back(ep);
                        }
                    }
                }
            }
        } else if has_glob_meta(&seg) {
            let allow_dot = seg.starts_with('.');
            for dir in frontier {
                if ctx.charge_path_budget(1, false) {
                    return Vec::new();
                }
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    if is_last {
                        if ctx.charge_path_budget(1, true) {
                            return Vec::new();
                        }
                        next_frontier.push(dir.join(seg_os));
                    }
                    continue;
                };
                let mut matched_any = false;
                for entry in entries.flatten() {
                    if ctx.charge_path_budget(1, false) {
                        return Vec::new();
                    }
                    let name_os = entry.file_name();
                    let name = name_os.to_string_lossy();
                    if name.starts_with('.') && !allow_dot {
                        continue;
                    }
                    if !path_seg_glob_match(&seg, &name) {
                        continue;
                    }
                    let ep = dir.join(&name_os);
                    if !is_last && !std::fs::metadata(&ep).is_ok_and(|m| m.is_dir()) {
                        continue;
                    }
                    if ctx.charge_path_budget(1, true) {
                        return Vec::new();
                    }
                    matched_any = true;
                    next_frontier.push(ep);
                }
                // Bash 3.2 matches `..` with dot-prefixed wildcards such as `.?` and `.[.]` even
                // though `read_dir` omits `.` and `..`. Check `..` explicitly so such globs
                // cannot bypass path-scope checks.
                if allow_dot && path_seg_glob_match(&seg, "..") {
                    if ctx.charge_path_budget(1, true) {
                        return Vec::new();
                    }
                    matched_any = true;
                    next_frontier.push(dir.join(".."));
                }
                // Preserve an unmatched final glob under an existing (possibly escaping-symlink)
                // directory so `rm -rf src/*/hl/*` inside an empty/dotfile-only `$HOME` still
                // triggers `escapes_root_via_symlink` on `hl`.
                if is_last && !matched_any {
                    if ctx.charge_path_budget(1, true) {
                        return Vec::new();
                    }
                    next_frontier.push(dir.join(seg_os));
                }
            }
        } else {
            for dir in frontier {
                if ctx.charge_path_budget(1, false) {
                    return Vec::new();
                }
                let ep = dir.join(seg_os);
                if is_last || std::fs::symlink_metadata(&ep).is_ok() {
                    if ctx.charge_path_budget(1, true) {
                        return Vec::new();
                    }
                    next_frontier.push(ep);
                }
            }
        }

        if next_frontier.is_empty() {
            return vec![resolved];
        }
        frontier = next_frontier;
    }

    frontier
        .into_iter()
        .map(|p| {
            let expanded_raw = p.to_string_lossy().into_owned();
            ResolvedPath {
                path: normalize_path(&p),
                raw_joined: p,
                unplaceable: false,
                expanded_raw,
            }
        })
        .collect()
}

/// Resolves `raw` logically while respecting `ctx.pwd_tainted` / `ctx.home_tainted` (set after
/// assignments to `PWD`, `OLDPWD`, `HOME`, or `CDPATH` in an earlier segment of the command).
fn resolve_logical_path_for_ctx(raw: &str, cwd: Option<&Path>, ctx: &MatchContext) -> ResolvedPath {
    let eff_cwd = if ctx.pwd_tainted { None } else { cwd };
    let eff_home = if ctx.home_tainted {
        None
    } else {
        ctx.home_dir.as_deref()
    };
    let mut r = resolve_logical_path(raw, eff_cwd, eff_home);
    if ctx.pwd_tainted
        && (raw.contains("$PWD")
            || raw.contains("${PWD}")
            || raw.contains("$(pwd)")
            || (!Path::new(raw).is_absolute() && !raw.starts_with('~')))
    {
        r.unplaceable = true;
    }
    if ctx.home_tainted
        && (raw.starts_with('~') || raw.contains("$HOME") || raw.contains("${HOME}"))
    {
        r.unplaceable = true;
    }
    r
}

/// Expands brace groups (`{src,~}`, `src/{a,../../../..}`) and on-disk globs (`src/*/hl/.zshrc`),
/// charging the per-classification expanded-path budget, and performs logical path resolution on
/// every alternative.
fn resolve_logical_paths_ctx(
    raw: &str,
    cwd: Option<&Path>,
    ctx: &MatchContext,
) -> Vec<ResolvedPath> {
    if ctx.is_path_budget_exceeded() {
        return Vec::new();
    }
    if path_exceeds_shape_bounds(raw) {
        return vec![ResolvedPath {
            path: PathBuf::from("/__tamma_oversized_path__"),
            raw_joined: PathBuf::from("/__tamma_oversized_path__"),
            unplaceable: true,
            expanded_raw: String::new(),
        }];
    }
    let (alts, overflow) = expand_path_braces(raw);
    if ctx.charge_path_budget(alts.len(), alts.len() > 1 || overflow) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for alt in alts {
        let mut r = resolve_logical_path_for_ctx(&alt, cwd, ctx);
        if overflow {
            r.unplaceable = true;
        }
        if !r.unplaceable && has_glob_meta(&r.expanded_raw) {
            out.extend(expand_on_disk_glob(r, ctx));
        } else {
            out.push(r);
        }
        if ctx.is_path_budget_exceeded() {
            return Vec::new();
        }
    }
    out
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Checks whether an on-disk path (or its nearest existing ancestor, or any symlink prefix below
/// `root` along the un-normalized path before `..` collapse) escapes `root` via symlink.
/// Uses per-classification memoization for `canonicalize` and `symlink_metadata`, and skips system
/// symlink prefixes above `root` (such as `/var -> /private/var` on macOS).
fn escapes_root_via_symlink(
    raw_joined: &Path,
    normalized: &Path,
    root: &Path,
    ctx: &MatchContext,
) -> bool {
    let Some(canon_root) = ctx.cached_canonicalize(root) else {
        return false;
    };

    // 1. Walk prefixes of the un-normalized path STRICTLY BELOW `root` before any `..` collapse:
    //    if any component on disk is a symlink whose target lies outside `canon_root` (e.g.
    //    `odocs/../secret.txt` where `odocs -> <outside>`), the kernel resolves the symlink first
    //    and escapes `root`. Skipping the `root` prefix avoids false positives on `/var -> /private/var`.
    let rel_and_base = raw_joined
        .strip_prefix(root)
        .ok()
        .map(|rel| (root, rel))
        .or_else(|| {
            raw_joined
                .strip_prefix(&canon_root)
                .ok()
                .map(|rel| (canon_root.as_path(), rel))
        });
    if let Some((base, rel)) = rel_and_base {
        let mut prefix = base.to_path_buf();
        for comp in rel.components() {
            prefix.push(comp.as_os_str());
            if matches!(comp, Component::Normal(_)) && ctx.cached_is_symlink(&prefix) {
                match ctx.cached_canonicalize(&prefix) {
                    Some(canon) if !canon.starts_with(&canon_root) => return true,
                    None => {
                        // Broken symlink: check its raw target conservatively.
                        if let Ok(target) = std::fs::read_link(&prefix) {
                            let resolved_target = if target.is_absolute() {
                                normalize_path(&target)
                            } else if let Some(parent) = prefix.parent() {
                                normalize_path(&parent.join(&target))
                            } else {
                                normalize_path(&target)
                            };
                            if !resolved_target.starts_with(&canon_root)
                                && !resolved_target.starts_with(root)
                            {
                                return true;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // 2. Check the nearest existing ancestor of BOTH the un-normalized and normalized paths.
    for candidate in [raw_joined, normalized] {
        let mut probe = Some(candidate);
        while let Some(cur) = probe {
            if let Some(canon) = ctx.cached_canonicalize(cur) {
                if !canon.starts_with(&canon_root) {
                    return true;
                }
                break;
            }
            probe = cur.parent();
        }
    }
    false
}

/// Returns true if `raw_joined` or `normalized` touches or traverses a symlink/hardlink created
/// earlier in the same compound command (e.g. `ln -s /tmp link && rm -rf link/important`).
fn path_traverses_created_link(raw_joined: &Path, normalized: &Path, links: &[PathBuf]) -> bool {
    if links.is_empty() {
        return false;
    }
    for link in links {
        if normalized == link || normalized.starts_with(link) {
            return true;
        }
        // Also walk prefixes of `raw_joined` before `..` collapse (`link/../foo`).
        let mut prefix = PathBuf::new();
        for comp in raw_joined.components() {
            prefix.push(comp.as_os_str());
            if normalize_path(&prefix) == *link {
                return true;
            }
        }
    }
    false
}

/// Computes `path.scope` (`run` | `project` | `outside`) from `MatchContext` roots.
/// Any unplaceable path (`$VAR`, `$(...)`, `~user`), symlink escape, or path through a link
/// created earlier in the same command returns `Some("outside")`.
fn infer_path_scope(resolved: &ResolvedPath, ctx: &MatchContext) -> Option<&'static str> {
    if resolved.unplaceable
        || path_traverses_created_link(&resolved.raw_joined, &resolved.path, &ctx.created_links)
    {
        return Some("outside");
    }
    let run_root = ctx.run_root.as_deref().map(normalize_path);
    let project_root = ctx
        .project_root
        .as_deref()
        .map(normalize_path)
        .or_else(|| run_root.clone());
    let scratch_root = ctx.scratch_root.as_deref().map(normalize_path);

    if let Some(ref sr) = scratch_root {
        if resolved.path.starts_with(sr) {
            if escapes_root_via_symlink(&resolved.raw_joined, &resolved.path, sr, ctx) {
                return Some("outside");
            }
            return Some("run");
        }
    }
    if let Some(ref rr) = run_root {
        if resolved.path.starts_with(rr) {
            if escapes_root_via_symlink(&resolved.raw_joined, &resolved.path, rr, ctx) {
                return Some("outside");
            }
            return Some("run");
        }
    }
    if let Some(ref pr) = project_root {
        if resolved.path.starts_with(pr) {
            if escapes_root_via_symlink(&resolved.raw_joined, &resolved.path, pr, ctx) {
                return Some("outside");
            }
            return Some("project");
        }
        return Some("outside");
    }
    None
}

/// Returns true if deleting `resolved` would destroy the repository's `.git` directory or wipe
/// the run/project root folder itself (`rm -rf .`, `rm -rf ./`, `rm -rf $PWD`, `rm -rf ./.git`).
fn targets_repo_data(resolved: &ResolvedPath, ctx: &MatchContext) -> bool {
    if resolved
        .path
        .components()
        .any(|c| matches!(c, Component::Normal(s) if s == ".git"))
    {
        return true;
    }
    if resolved.unplaceable {
        return false;
    }
    let run_root = ctx.run_root.as_deref().map(normalize_path);
    let project_root = ctx.project_root.as_deref().map(normalize_path);
    if let Some(ref rr) = run_root {
        if &resolved.path == rr {
            return true;
        }
        if let Some(ref pr) = project_root {
            if &resolved.path == pr
                || (resolved.path.starts_with(pr) && rr.starts_with(&resolved.path))
            {
                return true;
            }
        }
    } else if let Some(ref pr) = project_root {
        if &resolved.path == pr {
            return true;
        }
    }
    false
}

/// Returns `true` for `.env.example`, `.env.sample`, and `.env.template` (§6 & §15 note 3).
fn is_env_example_file(path_str: &str) -> bool {
    let norm = path_str.replace('\\', "/");
    let base = norm
        .rsplit('/')
        .next()
        .unwrap_or(&norm)
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        ".env.example" | ".env.sample" | ".env.template"
    )
}

/// Matches a `Read(...)` or `Edit(...)` glob pattern against a path.
fn path_rule_matches(
    pattern: &str,
    raw_path: &str,
    resolved: &ResolvedPath,
    ctx: &MatchContext,
) -> bool {
    let resolved_slash = resolved.path.to_string_lossy().replace('\\', "/");
    let raw_slash = raw_path.trim().replace('\\', "/");
    let expanded_slash = resolved.expanded_raw.replace('\\', "/");

    // Relative path inside run_root or project_root (for rules like `Edit(.claude/**)`, `Read(**/.env)`).
    let rel_to_run = if resolved.unplaceable {
        None
    } else {
        ctx.run_root.as_deref().map(normalize_path).and_then(|rr| {
            resolved
                .path
                .strip_prefix(&rr)
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
        })
    };
    let rel_to_project = if resolved.unplaceable {
        None
    } else {
        ctx.project_root
            .as_deref()
            .map(normalize_path)
            .and_then(|pr| {
                resolved
                    .path
                    .strip_prefix(&pr)
                    .ok()
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
            })
    };

    let mut pat = pattern.trim().replace('\\', "/");

    // Expand `${run.scratch}` / `${project.root}`.
    if pat.contains("${run.scratch}") {
        let Some(ref sr) = ctx.scratch_root else {
            return false;
        };
        let sr_s = normalize_path(sr).to_string_lossy().replace('\\', "/");
        pat = pat.replace("${run.scratch}", &sr_s);
    }
    if pat.contains("${project.root}") {
        let Some(pr) = ctx.project_root.as_ref().or(ctx.run_root.as_ref()) else {
            return false;
        };
        let pr_s = normalize_path(pr).to_string_lossy().replace('\\', "/");
        pat = pat.replace("${project.root}", &pr_s);
    }

    // Double leading slash (`//usr/include/**`) denotes filesystem root `/usr/include/**`.
    if let Some(stripped) = pat.strip_prefix("//") {
        let abs_pat = format!("/{stripped}");
        return path_glob_match(&abs_pat, &resolved_slash)
            || path_glob_match(&abs_pat, &raw_slash)
            || path_glob_match(&abs_pat, &expanded_slash);
    }

    // Tilde home prefix (`~/.cargo/registry/**`, `~/.ssh/**`, `~/Library/LaunchAgents/**`).
    if let Some(rest) = pat.strip_prefix("~/") {
        if raw_slash.starts_with("~/") && path_glob_match(&pat, &raw_slash) {
            return true;
        }
        if expanded_slash.starts_with("~/") && path_glob_match(&pat, &expanded_slash) {
            return true;
        }
        // `~otheruser/.ssh/id_rsa` matches `~/.ssh/**`.
        if let Some(after_tilde) = raw_slash.strip_prefix('~') {
            if let Some((_, tail)) = after_tilde.split_once('/') {
                if path_glob_match(rest, tail) {
                    return true;
                }
            }
        }
        if let Some(ref home) = ctx.home_dir {
            let home_s = normalize_path(home).to_string_lossy().replace('\\', "/");
            let expanded_pat = format!("{}/{}", home_s.trim_end_matches('/'), rest);
            if path_glob_match(&expanded_pat, &resolved_slash) {
                return true;
            }
        }
        // Also match `/Users/<any>/<rest>` and `/home/<any>/<rest>` so paths like
        // `/Users/$USER/.aws/credentials` still hit `Read(~/.aws/**)`.
        for user_home_prefix in ["/Users/*/", "/home/*/"] {
            let any_home_pat = format!("{user_home_prefix}{rest}");
            if path_glob_match(&any_home_pat, &resolved_slash)
                || path_glob_match(&any_home_pat, &raw_slash)
                || path_glob_match(&any_home_pat, &expanded_slash)
            {
                return true;
            }
        }
        return false;
    }

    // Absolute pattern (e.g. expanded `${project.root}/**`).
    if pat.starts_with('/') {
        return path_glob_match(&pat, &resolved_slash);
    }

    // Relative pattern: test against relative paths (run_root / project_root) and raw path.
    if let Some(ref rel) = rel_to_run {
        if path_glob_match(&pat, rel) {
            return true;
        }
    }
    if let Some(ref rel) = rel_to_project {
        if path_glob_match(&pat, rel) {
            return true;
        }
    }
    // For `**/` patterns, also match against the full resolved path (e.g., `/tmp/.env` matches `**/.env`).
    if pat.starts_with("**/")
        && (path_glob_match(&pat, &resolved_slash) || path_glob_match(&pat, &expanded_slash))
    {
        return true;
    }
    path_glob_match(&pat, &raw_slash) || path_glob_match(&pat, &expanded_slash)
}

fn classify_read_single(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    raw_path: &str,
    resolved: &ResolvedPath,
    resolver: &dyn LevelResolver,
) -> Classification {
    let mut facts = ctx.facts.clone();
    if !facts.contains_key("path.scope") {
        if let Some(scope) = infer_path_scope(resolved, ctx) {
            facts.set("path.scope", scope);
        }
    }
    // If an on-disk symlink resolves to another path (e.g. `link/.ssh` -> `~/.ssh` or
    // `src/sub/hl/.ssh/*` -> `~/.ssh/*`), also test `Read(...)` secret rules against the
    // canonicalized path so symlinked secret reads hit 101.
    let canon_resolved: Option<(String, ResolvedPath)> =
        canonicalize_with_suffix(&resolved.raw_joined, ctx).and_then(|canon| {
            let norm_canon = normalize_path(&canon);
            if norm_canon == resolved.path {
                None
            } else {
                let canon_str = norm_canon.to_string_lossy().into_owned();
                let cr = ResolvedPath {
                    path: norm_canon,
                    raw_joined: canon,
                    unplaceable: resolved.unplaceable,
                    expanded_raw: canon_str.clone(),
                };
                Some((canon_str, cr))
            }
        });

    let is_env_example = is_env_example_file(raw_path)
        || is_env_example_file(&resolved.path.to_string_lossy())
        || canon_resolved
            .as_ref()
            .is_some_and(|(cs, _)| is_env_example_file(cs));

    // H16: Unified shared sensitive-file list used identically by direct reads (`cat`, `Read`,
    // `git show <rev>:path`), recursive search/archive walks, and index checks.
    if !is_env_example
        && (is_sensitive_file_path(&resolved.path)
            || is_sensitive_file_path(Path::new(raw_path))
            || canon_resolved
                .as_ref()
                .is_some_and(|(_, cr)| is_sensitive_file_path(&cr.path)))
    {
        if let Some(act) = matrix.action_by_id("fs.read.secrets") {
            return build_classification(
                matrix,
                act,
                resolver,
                MatchedBy::Rule,
                0,
                1,
                false,
                false,
            );
        }
    }

    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    for action in &matrix.actions {
        for rule in &action.match_rules {
            let Some(inner) = rule.strip_prefix("Read(").and_then(|s| s.strip_suffix(')')) else {
                continue;
            };
            // §6 & §15 note 3: `.env.example`, `.env.sample`, `.env.template` are ordinary reads.
            if action.id == "fs.read.secrets" && is_env_example && inner.contains(".env") {
                continue;
            }
            let rule_matched = path_rule_matches(inner, raw_path, resolved, ctx)
                || canon_resolved
                    .as_ref()
                    .is_some_and(|(cs, cr)| path_rule_matches(inner, cs, cr, ctx));
            if rule_matched && evaluate_when(matrix, action, &facts, &mut unknown_facts) {
                let level = matrix
                    .effective_level_with(&action.id, resolver)
                    .map_or(action.level, |(l, _)| l);
                candidates.push(MatchedCandidate {
                    action,
                    rule_key: rule.as_str(),
                    has_when: !action.when.is_empty(),
                    level,
                });
            }
        }
    }

    if let Some(winner) = select_winner(&candidates) {
        return build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        );
    }

    if let Some(fb) = matrix.fallback_action("Read") {
        build_classification(
            matrix,
            fb,
            resolver,
            MatchedBy::Fallback,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        )
    } else {
        unknown_classification(1)
    }
}

fn classify_read(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    raw_path: &str,
    resolver: &dyn LevelResolver,
) -> Classification {
    if ctx.is_path_budget_exceeded() {
        return unknown_classification(1);
    }
    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    let (alts, overflow) = expand_path_braces(raw_path);
    if ctx.charge_path_budget(alts.len(), alts.len() > 1 || overflow) {
        return unknown_classification(1);
    }
    let mut best: Option<Classification> = None;
    for alt in &alts {
        let mut resolved = resolve_logical_path_for_ctx(alt, cwd, ctx);
        if overflow {
            resolved.unplaceable = true;
        }
        if !resolved.unplaceable && has_glob_meta(&resolved.expanded_raw) {
            let expanded = expand_on_disk_glob(resolved, ctx);
            if ctx.is_path_budget_exceeded() {
                return unknown_classification(1);
            }
            for er in expanded {
                let cls = classify_read_single(matrix, ctx, &er.expanded_raw, &er, resolver);
                if best.as_ref().is_none_or(|b| cls.level > b.level) {
                    best = Some(cls);
                }
            }
        } else {
            let cls = classify_read_single(matrix, ctx, alt, &resolved, resolver);
            if best.as_ref().is_none_or(|b| cls.level > b.level) {
                best = Some(cls);
            }
        }
    }
    best.unwrap_or_else(|| unknown_classification(1))
}

fn classify_edit_single(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    raw_path: &str,
    resolved: &ResolvedPath,
    resolver: &dyn LevelResolver,
) -> Classification {
    let mut facts = ctx.facts.clone();
    if !facts.contains_key("path.scope") {
        if let Some(scope) = infer_path_scope(resolved, ctx) {
            facts.set("path.scope", scope);
        }
    }
    let scope_is_outside = facts.get("path.scope") == Some("outside")
        || (!facts.contains_key("path.scope") && infer_path_scope(resolved, ctx).is_none());
    let canon_resolved: Option<(String, ResolvedPath)> =
        canonicalize_with_suffix(&resolved.raw_joined, ctx).and_then(|canon| {
            let norm_canon = normalize_path(&canon);
            if norm_canon == resolved.path {
                None
            } else {
                let canon_str = norm_canon.to_string_lossy().into_owned();
                let cr = ResolvedPath {
                    path: norm_canon,
                    raw_joined: canon,
                    unplaceable: resolved.unplaceable,
                    expanded_raw: canon_str.clone(),
                };
                Some((canon_str, cr))
            }
        });

    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    for action in &matrix.actions {
        for rule in &action.match_rules {
            let Some(inner) = rule.strip_prefix("Edit(").and_then(|s| s.strip_suffix(')')) else {
                continue;
            };
            // Writing outside the project always escalates via `fs.write.outside` (101) unless
            // a more specific outside-project rule like `schedule.os` (101) matches.
            if scope_is_outside && action.level < ALWAYS_HUMAN && !inner.starts_with("~/") {
                continue;
            }
            let rule_matched = path_rule_matches(inner, raw_path, resolved, ctx)
                || canon_resolved
                    .as_ref()
                    .is_some_and(|(cs, cr)| path_rule_matches(inner, cs, cr, ctx));
            if rule_matched && evaluate_when(matrix, action, &facts, &mut unknown_facts) {
                let level = matrix
                    .effective_level_with(&action.id, resolver)
                    .map_or(action.level, |(l, _)| l);
                candidates.push(MatchedCandidate {
                    action,
                    rule_key: rule.as_str(),
                    has_when: !action.when.is_empty(),
                    level,
                });
            }
        }
    }

    if let Some(winner) = select_winner(&candidates) {
        return build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        );
    }

    if let Some(fb) = matrix.fallback_action("Edit") {
        build_classification(
            matrix,
            fb,
            resolver,
            MatchedBy::Fallback,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        )
    } else {
        unknown_classification(1)
    }
}

fn classify_edit(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    raw_path: &str,
    resolver: &dyn LevelResolver,
) -> Classification {
    if ctx.is_path_budget_exceeded() {
        return unknown_classification(1);
    }
    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    let (alts, overflow) = expand_path_braces(raw_path);
    if ctx.charge_path_budget(alts.len(), alts.len() > 1 || overflow) {
        return unknown_classification(1);
    }
    let mut best: Option<Classification> = None;
    for alt in &alts {
        let mut resolved = resolve_logical_path_for_ctx(alt, cwd, ctx);
        if overflow {
            resolved.unplaceable = true;
        }
        if !resolved.unplaceable && has_glob_meta(&resolved.expanded_raw) {
            let expanded = expand_on_disk_glob(resolved, ctx);
            if ctx.is_path_budget_exceeded() {
                return unknown_classification(1);
            }
            for er in expanded {
                let cls = classify_edit_single(matrix, ctx, &er.expanded_raw, &er, resolver);
                if best.as_ref().is_none_or(|b| cls.level > b.level) {
                    best = Some(cls);
                }
            }
        } else {
            let cls = classify_edit_single(matrix, ctx, alt, &resolved, resolver);
            if best.as_ref().is_none_or(|b| cls.level > b.level) {
                best = Some(cls);
            }
        }
    }
    best.unwrap_or_else(|| unknown_classification(1))
}

/// Wrapper-stripping result for a single shell command segment.
struct StrippedCommand {
    argv: Vec<String>,
    elevated: bool,
    opaque: bool,
    opaque_inner_script: Option<String>,
    extra_scripts: Vec<String>,
    env_assignments: Vec<(String, String)>,
    saw_nohup: bool,
    chdir_override: Option<String>,
}

fn split_env_assignment(word: &str) -> Option<(&str, &str)> {
    let (name, val) = word.split_once('=')?;
    if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        Some((name, val))
    } else {
        None
    }
}

fn is_env_assignment(word: &str) -> bool {
    split_env_assignment(word).is_some()
}

/// Short allowlist of display/locale/logging environment variables that cannot redirect execution,
/// config loading, or target paths. Any env prefix NOT on this allowlist floors at >= 85.
fn is_harmless_env_var(name: &str) -> bool {
    name.starts_with("LC_")
        || matches!(
            name,
            "LANG"
                | "LANGUAGE"
                | "TZ"
                | "NO_COLOR"
                | "FORCE_COLOR"
                | "CLICOLOR"
                | "CLICOLOR_FORCE"
                | "COLORTERM"
                | "TERM"
                | "COLUMNS"
                | "LINES"
                | "RUST_LOG"
                | "RUST_BACKTRACE"
                | "CI"
                | "DEBIAN_FRONTEND"
                | "NONINTERACTIVE"
        )
}

/// Git environment variables that redirect config, hooks, diff/pager/editor execution, or repo
/// location — escalated to `fs.write.git_hooks` (90) at minimum.
fn is_git_code_exec_env_var(name: &str) -> bool {
    name.starts_with("GIT_CONFIG_KEY_")
        || name.starts_with("GIT_CONFIG_VALUE_")
        || matches!(
            name,
            "GIT_CONFIG_COUNT"
                | "GIT_CONFIG_PARAMETERS"
                | "GIT_CONFIG_GLOBAL"
                | "GIT_CONFIG_SYSTEM"
                | "GIT_CONFIG"
                | "GIT_EXTERNAL_DIFF"
                | "GIT_PAGER"
                | "GIT_EDITOR"
                | "GIT_SEQUENCE_EDITOR"
                | "GIT_SSH"
                | "GIT_SSH_COMMAND"
                | "GIT_EXEC_PATH"
                | "GIT_ASKPASS"
                | "GIT_PROXY_COMMAND"
                | "GIT_TEMPLATE_DIR"
                | "GIT_DIR"
                | "GIT_WORK_TREE"
                | "GIT_COMMON_DIR"
                | "GIT_INDEX_FILE"
        )
}

/// Environment variables whose values are executed directly as shell commands by tools.
fn is_command_value_env_var(name: &str) -> bool {
    matches!(
        name,
        "GIT_EXTERNAL_DIFF"
            | "GIT_PAGER"
            | "GIT_EDITOR"
            | "GIT_SEQUENCE_EDITOR"
            | "GIT_SSH_COMMAND"
            | "GIT_ASKPASS"
            | "GIT_PROXY_COMMAND"
            | "PAGER"
            | "EDITOR"
            | "VISUAL"
            | "PROMPT_COMMAND"
    )
}

/// Returns true if `tok` is a short-flag cluster containing `flag_char` (e.g. `-ec`, `-uec`, `-c` for `'c'`).
fn short_flag_contains(tok: &str, flag_char: char) -> bool {
    let Some(rest) = tok.strip_prefix('-') else {
        return false;
    };
    !rest.is_empty()
        && !rest.starts_with('-')
        && rest.chars().all(|c| c.is_ascii_alphabetic())
        && rest.contains(flag_char)
}

fn is_shell_binary(name: &str) -> bool {
    matches!(
        name,
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "ash" | "csh" | "tcsh"
    )
}

/// Joins argv tokens back into a matchable command string, normalizing `argv[0]` to its basename
/// (so `/usr/local/bin/tamma dial 100` matches `Bash(tamma dial*)`).
fn join_argv_with_basename(argv: &[String]) -> String {
    argv.iter()
        .enumerate()
        .map(|(idx, a)| {
            let s = if idx == 0 {
                a.rsplit(['/', '\\']).next().unwrap_or(a.as_str())
            } else {
                a.as_str()
            };
            if s.is_empty() || s.contains(' ') || s.contains('\t') {
                format!("\"{s}\"")
            } else {
                s.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Extracts the inner command run by `xargs [flags...] <cmd> [args...]`.
fn extract_xargs_inner_command(rest: &[String]) -> Option<String> {
    let mut j = 1usize;
    while j < rest.len() {
        let arg = rest[j].as_str();
        if arg == "--" {
            j += 1;
            break;
        }
        if !arg.starts_with('-') {
            break;
        }
        j += 1;
        // Flags that consume a separate argument token.
        if matches!(
            arg,
            "-I" | "-L"
                | "-l"
                | "-n"
                | "-P"
                | "-d"
                | "-E"
                | "-e"
                | "-s"
                | "-J"
                | "-R"
                | "-a"
                | "--replace"
                | "--max-lines"
                | "--max-args"
                | "--max-procs"
                | "--delimiter"
                | "--eof"
                | "--max-chars"
                | "--arg-file"
        ) && j < rest.len()
        {
            j += 1;
        }
    }
    if j < rest.len() {
        Some(join_argv_with_basename(&rest[j..]))
    } else {
        None
    }
}

fn strip_wrappers_argv(
    matrix: &ActionMatrix,
    argv: Vec<String>,
    here_string: Option<&str>,
) -> StrippedCommand {
    if argv.is_empty() {
        return StrippedCommand {
            argv: Vec::new(),
            elevated: false,
            opaque: false,
            opaque_inner_script: None,
            extra_scripts: Vec::new(),
            env_assignments: Vec::new(),
            saw_nohup: false,
            chdir_override: None,
        };
    }

    let strip_set: BTreeSet<&str> = matrix.wrappers.strip.iter().map(String::as_str).collect();
    let elevate_set: BTreeSet<&str> = matrix.wrappers.elevate.iter().map(String::as_str).collect();
    let opaque_list: Vec<&str> = matrix.wrappers.opaque.iter().map(String::as_str).collect();

    let mut i = 0;
    let mut elevated = false;
    let mut saw_nohup = false;
    let mut env_assignments: Vec<(String, String)> = Vec::new();
    let mut extra_scripts: Vec<String> = Vec::new();
    let mut wrapper_opaque = false;
    let mut chdir_override: Option<String> = None;

    while i < argv.len() {
        let word = argv[i].as_str();
        // Leading KEY=VAL assignment (unless it's the only token).
        if let Some((k, v)) = split_env_assignment(word) {
            if i + 1 < argv.len() {
                env_assignments.push((k.to_owned(), v.to_owned()));
                i += 1;
                continue;
            }
        }
        let base = word.rsplit(['/', '\\']).next().unwrap_or(word);

        // `su -c "<cmd>"` (or `su -lc`, `su -ec`, etc.)
        if base == "su" && elevate_set.contains("su -c") {
            let mut j = i + 1;
            let mut script: Option<String> = None;
            while j < argv.len() {
                if short_flag_contains(&argv[j], 'c') {
                    if let Some(cmd) = argv.get(j + 1) {
                        script = Some(cmd.clone());
                    }
                    break;
                }
                j += 1;
            }
            if let Some(cmd) = script {
                let inner_tokens = shlex::split(&cmd)
                    .unwrap_or_else(|| cmd.split_whitespace().map(str::to_owned).collect());
                let mut sub = strip_wrappers_argv(matrix, inner_tokens, None);
                sub.elevated = true;
                sub.saw_nohup |= saw_nohup;
                sub.opaque |= wrapper_opaque;
                sub.env_assignments.extend(env_assignments);
                sub.extra_scripts.extend(extra_scripts);
                if sub.chdir_override.is_none() {
                    sub.chdir_override = chdir_override;
                }
                return sub;
            }
        }

        if elevate_set.contains(base) {
            elevated = true;
            i += 1;
            if base == "runas" {
                // Windows `runas /user:admin /noprofile <cmd>` uses `/flag` syntax.
                while i < argv.len() && argv[i].starts_with('/') {
                    i += 1;
                }
            } else {
                while i < argv.len() && (argv[i].starts_with('-') || is_env_assignment(&argv[i])) {
                    if let Some((k, v)) = split_env_assignment(&argv[i]) {
                        env_assignments.push((k.to_owned(), v.to_owned()));
                        i += 1;
                        continue;
                    }
                    let flag = argv[i].as_str();
                    i += 1;
                    if flag == "--" {
                        break;
                    }
                    if matches!(flag, "-u" | "-g" | "-C" | "-h" | "-p" | "-r" | "-t" | "-U")
                        && i < argv.len()
                    {
                        i += 1;
                    }
                }
            }
            continue;
        }

        if strip_set.contains(base) {
            // Bare `env` / `env -0` / `env -u X` (no inner command after flags/assignments)
            // is NOT a wrapper — it dumps environment variables (`fs.read.secrets`, 101).
            // `env -S '<cmd>' ...` / `env --split-string='<cmd>' ...` executes the split string!
            // Structural rule B5: any `env` option other than plain `NAME=val` (`-C`/`--chdir`,
            // `-P`/`-P...`, `-S`, `-i`, `-u`, etc.) floors at 85 (`wrapper_opaque = true`), and
            // `-C`/`--chdir` also updates `chdir_override` so inner relative paths resolve there.
            if base == "env" {
                let mut probe = i + 1;
                let mut local_envs = Vec::new();
                let mut split_string_arg: Option<String> = None;
                let mut saw_env_option = false;
                while probe < argv.len()
                    && (argv[probe].starts_with('-') || is_env_assignment(&argv[probe]))
                {
                    if let Some((k, v)) = split_env_assignment(&argv[probe]) {
                        local_envs.push((k.to_owned(), v.to_owned()));
                        probe += 1;
                        continue;
                    }
                    saw_env_option = true;
                    let flag = argv[probe].as_str();
                    probe += 1;
                    if flag == "--" {
                        break;
                    }
                    if matches!(flag, "-S" | "--split-string") {
                        if let Some(s) = argv.get(probe) {
                            split_string_arg = Some(s.clone());
                            probe += 1;
                        }
                        continue;
                    }
                    if let Some(s) = flag
                        .strip_prefix("--split-string=")
                        .or_else(|| flag.strip_prefix("-S").filter(|r| !r.is_empty()))
                    {
                        split_string_arg = Some(s.to_owned());
                        continue;
                    }
                    if matches!(flag, "-C" | "--chdir") {
                        if let Some(dir) = argv.get(probe) {
                            chdir_override = Some(dir.clone());
                            probe += 1;
                        }
                        continue;
                    }
                    if let Some(dir) = flag
                        .strip_prefix("--chdir=")
                        .or_else(|| flag.strip_prefix("-C").filter(|r| !r.is_empty()))
                    {
                        chdir_override = Some(dir.to_owned());
                        continue;
                    }
                    if flag == "-P" && probe < argv.len() {
                        probe += 1;
                        continue;
                    }
                    if flag.starts_with("-P") && flag.len() > 2 {
                        continue;
                    }
                    if matches!(flag, "-u" | "--unset") && probe < argv.len() {
                        probe += 1;
                    }
                }
                if saw_env_option {
                    wrapper_opaque = true;
                }
                if let Some(split_str) = split_string_arg {
                    env_assignments.extend(local_envs);
                    wrapper_opaque = true;
                    // `env -S 'rm -rf ~' ls` executes `rm -rf ~ ls`; classify the split command!
                    let combined = if probe < argv.len() {
                        format!("{split_str} {}", shell_quote_argv(&argv[probe..]))
                    } else {
                        split_str.clone()
                    };
                    extra_scripts.push(split_str);
                    extra_scripts.push(combined);
                    i = probe;
                    continue;
                }
                if probe >= argv.len() {
                    break;
                }
                env_assignments.extend(local_envs);
                i = probe;
                continue;
            }
            // `exec` with a command (`exec rm -rf ~`, `exec -a foo cmd`, `exec -- cmd`) is a
            // transparent wrapper; bare `exec 3<file` (only redirects, no command) stops here.
            if base == "exec" {
                let mut probe = i + 1;
                while probe < argv.len() && argv[probe].starts_with('-') {
                    let flag = argv[probe].as_str();
                    probe += 1;
                    if flag == "--" {
                        break;
                    }
                    if flag == "-a" && probe < argv.len() {
                        probe += 1;
                    }
                }
                if probe >= argv.len() {
                    break;
                }
                i = probe;
                continue;
            }
            if base == "nohup" {
                saw_nohup = true;
            }
            i += 1;
            while i < argv.len() && argv[i].starts_with('-') {
                let flag = argv[i].as_str();
                i += 1;
                if flag == "--" {
                    break;
                }
                if matches!(flag, "-n" | "-s" | "-k" | "-i" | "-o" | "-e") && i < argv.len() {
                    i += 1;
                }
            }
            if base == "timeout" && i < argv.len() {
                // Skip duration operand (e.g. `timeout 30s cmd`).
                i += 1;
            }
            continue;
        }

        break;
    }

    let rest = if i < argv.len() {
        argv[i..].to_vec()
    } else {
        Vec::new()
    };

    // Detect opaque wrappers driven by `[wrappers].opaque` plus common shells (`-c` clusters, `<<<`).
    let mut opaque = wrapper_opaque;
    let mut opaque_inner_script = None;
    if let Some(first) = rest
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
    {
        let second = rest.get(1).map(String::as_str);

        // Check `matrix.wrappers.opaque` entries (single-word like `eval`/`xargs`/`npx`/`ssh`,
        // or two-word like `docker exec`, `sh -c`, `bash -c`).
        for entry in &opaque_list {
            let parts: Vec<&str> = entry.split_whitespace().collect();
            match parts.as_slice() {
                [w] if *w == first => {
                    opaque = true;
                }
                [w1, w2] if *w1 == first && second == Some(*w2) => {
                    opaque = true;
                }
                _ => {}
            }
        }

        if is_shell_binary(first) {
            let mut j = 1usize;
            while j < rest.len() {
                let arg = rest[j].as_str();
                if arg == "--" {
                    break;
                }
                if matches!(arg, "-o" | "+o") {
                    j += 2;
                    continue;
                }
                if short_flag_contains(arg, 'c') {
                    opaque = true;
                    opaque_inner_script = rest.get(j + 1).cloned();
                    break;
                }
                j += 1;
            }
            if opaque_inner_script.is_none() {
                if let Some(hs) = here_string {
                    opaque = true;
                    opaque_inner_script = Some(hs.to_owned());
                }
            }
        } else if first == "eval" {
            opaque = true;
            if rest.len() > 1 {
                opaque_inner_script = Some(rest[1..].join(" "));
            }
        } else if first == "xargs" {
            opaque = true;
            opaque_inner_script = extract_xargs_inner_command(&rest);
        }
    }

    StrippedCommand {
        argv: rest,
        elevated,
        opaque,
        opaque_inner_script,
        extra_scripts,
        env_assignments,
        saw_nohup,
        chdir_override,
    }
}

/// Advances past an ANSI-C single-quoted string `$'...'` starting at `i` (where `bytes[i] == b'$'`
/// and `bytes[i + 1] == b'\''`), honoring `\` escapes (`\'`, `\\`, `\x72`, etc.). Returns the index
/// immediately after the closing `'`, or `None` if unclosed.
fn skip_ansi_c_single_quote(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.get(i) != Some(&b'$') || bytes.get(i + 1) != Some(&b'\'') {
        return None;
    }
    let mut j = i + 2;
    while j < bytes.len() {
        if bytes[j] == b'\\' {
            j += 2;
            continue;
        }
        if bytes[j] == b'\'' {
            return Some(j + 1);
        }
        j += 1;
    }
    None
}

/// Shell word separator predicate (H3): ONLY ASCII space, tab, and newline separate words in
/// bash and zsh. Control bytes such as `\r`, `\f`, `\v`, NUL, and ESC are word characters, never
/// whitespace.
#[inline]
fn is_shell_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n')
}

/// Returns true if byte index `i` is a word boundary where `#` starts a shell comment.
/// Note: `{` is intentionally excluded because `${#VAR}` is parameter length, never a comment.
fn is_comment_start(bytes: &[u8], i: usize) -> bool {
    bytes.get(i) == Some(&b'#')
        && (i == 0
            || is_shell_ws(bytes[i - 1])
            || matches!(bytes[i - 1], b';' | b'&' | b'|' | b'('))
}

/// Skips from `#` to the next `\n` (leaving `\n` for the caller to consume) or EOF.
fn skip_shell_comment(bytes: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < bytes.len() && bytes[j] != b'\n' {
        j += 1;
    }
    j
}

/// Returns true if `&` at `i` is a lone background/command-separator operator (NOT `&&`, `>&`,
/// `<&`, `&>`, or `|&`).
fn is_lone_background_amp(bytes: &[u8], i: usize) -> bool {
    if bytes.get(i) != Some(&b'&') {
        return false;
    }
    let next = bytes.get(i + 1).copied();
    let prev = if i > 0 { Some(bytes[i - 1]) } else { None };
    !matches!(next, Some(b'&') | Some(b'>'))
        && !matches!(prev, Some(b'>') | Some(b'<') | Some(b'|'))
}

/// Positive "simple subset" grammar gate (A'): returns `true` ONLY when `command` consists
/// strictly of simple commands joined by `;`, `&&`, `||`, `|`, or `\n`, using only plain words,
/// safe single/double quotes, plain `$NAME` variables, last-segment non-dot globs, and the
/// allowlisted redirection forms (`>`, `>>`, `<`, `2>&1`, `>&2`, `1>&2`, `>/dev/null`,
/// `2>/dev/null`, `&>/dev/null`, `>/dev/stdout`, `>/dev/stderr`). Anything outside this subset
/// floors at `shell.run` (85) while deeper analysis still runs to catch 90/95/101 escalations.
fn is_in_simple_subset(command: &str) -> bool {
    let bytes = command.as_bytes();
    // H3: Any control byte other than `\t` and `\n` (`\r`, `\f`, `\v`, NUL, ESC, DEL, etc.)
    // puts the command outside the simple subset -> floor 85.
    if bytes
        .iter()
        .any(|&b| (b < 0x20 && !matches!(b, b'\t' | b'\n')) || b == 0x7f)
    {
        return false;
    }
    let mut i = 0usize;
    let mut at_cmd_start = true;

    let is_boundary = |idx: usize| -> bool {
        bytes
            .get(idx)
            .is_none_or(|b| is_shell_ws(*b) || matches!(*b, b';' | b'&' | b'|' | b'<' | b'>'))
    };

    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let b = bytes[i];
        // `#` at word boundary starts a comment to `\n`.
        if b == b'#' {
            i = skip_shell_comment(bytes, i);
            continue;
        }
        if b == b'\n' || b == b';' {
            i += 1;
            at_cmd_start = true;
            continue;
        }
        if b == b'&' {
            if bytes.get(i + 1) == Some(&b'&') {
                i += 2;
                at_cmd_start = true;
                continue;
            }
            // Only `&>/dev/null` or `&> /dev/null` is allowed for `&>`.
            if bytes.get(i + 1) == Some(&b'>') {
                let mut j = i + 2;
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                }
                if command[j..].starts_with("/dev/null") && is_boundary(j + "/dev/null".len()) {
                    i = j + "/dev/null".len();
                    continue;
                }
                return false;
            }
            // Lone `&` (backgrounding) is outside the simple subset.
            return false;
        }
        if b == b'|' {
            if bytes.get(i + 1) == Some(&b'|') {
                i += 2;
                at_cmd_start = true;
                continue;
            }
            if bytes.get(i + 1) == Some(&b'&') {
                // `|&` is outside the simple subset.
                return false;
            }
            i += 1;
            at_cmd_start = true;
            continue;
        }

        // Exact allowlisted fd-dup and std-stream/null redirections.
        let rest = &command[i..];
        let mut matched_fixed_redir = false;
        for fixed in ["2>&1", "1>&2", ">&2"] {
            if rest.starts_with(fixed) && is_boundary(i + fixed.len()) {
                i += fixed.len();
                matched_fixed_redir = true;
                break;
            }
        }
        if matched_fixed_redir {
            continue;
        }
        for (prefix, allowed_targets) in [
            ("2>", &["/dev/null", "/dev/stderr"][..]),
            ("1>", &["/dev/null", "/dev/stdout"][..]),
        ] {
            if rest.starts_with(prefix) && !rest[prefix.len()..].starts_with(['>', '&', '|']) {
                let mut j = i + prefix.len();
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                }
                let mut ok = false;
                for tgt in allowed_targets {
                    if command[j..].starts_with(tgt) && is_boundary(j + tgt.len()) {
                        i = j + tgt.len();
                        ok = true;
                        break;
                    }
                }
                if ok {
                    matched_fixed_redir = true;
                    break;
                }
                return false;
            }
        }
        if matched_fixed_redir {
            continue;
        }

        // Plain `>`, `>>`, `<` redirections to a single simple word.
        if b == b'>' || b == b'<' {
            let next = bytes.get(i + 1).copied();
            if b == b'<' && matches!(next, Some(b'<') | Some(b'>') | Some(b'&') | Some(b'(')) {
                return false;
            }
            if b == b'>' && matches!(next, Some(b'&') | Some(b'|') | Some(b'(')) {
                return false;
            }
            i += if b == b'>' && next == Some(b'>') {
                2
            } else {
                1
            };
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                i += 1;
            }
            if parse_simple_word(bytes, &mut i).is_none() {
                return false;
            }
            continue;
        }

        // Parse a simple word and enforce word/glob/reserved-word rules.
        let Some((word, saw_quotes)) = parse_simple_word(bytes, &mut i) else {
            return false;
        };
        // Reject any unlisted fd-prefixed redirection like `3>foo` or `0<bar`.
        if !saw_quotes
            && !word.is_empty()
            && word.bytes().all(|c| c.is_ascii_digit())
            && matches!(bytes.get(i), Some(b'>' | b'<'))
        {
            return false;
        }
        if at_cmd_start {
            if !saw_quotes && is_env_assignment(&word) {
                continue;
            }
            if !saw_quotes
                && matches!(
                    word.as_str(),
                    "case"
                        | "esac"
                        | "if"
                        | "then"
                        | "elif"
                        | "else"
                        | "fi"
                        | "for"
                        | "while"
                        | "until"
                        | "do"
                        | "done"
                        | "select"
                        | "coproc"
                        | "function"
                        | "in"
                        | "{"
                        | "}"
                        | "[["
                        | "]]"
                        | "!"
                )
            {
                return false;
            }
            at_cmd_start = false;
        }
    }

    true
}

/// Parses one word in the A' simple-subset grammar, enforcing allowed characters, quote rules
/// (no `\`, `$(`, `${`, or backtick inside `"..."`), plain `$NAME` variable syntax, and the
/// last-segment non-dot glob restriction.
fn parse_simple_word(bytes: &[u8], idx: &mut usize) -> Option<(String, bool)> {
    let mut i = *idx;
    if i >= bytes.len() {
        return None;
    }
    let mut word = String::new();
    let mut saw_any = false;
    let mut saw_quotes = false;
    let mut unquoted_glob_positions: Vec<usize> = Vec::new();

    while i < bytes.len() {
        let b = bytes[i];
        if is_shell_ws(b) || matches!(b, b';' | b'&' | b'|' | b'<' | b'>') {
            break;
        }
        // H4: An unquoted leading `=` triggers zsh `EQUALS` command-path expansion (`=ls`, `=git`).
        if !saw_any && b == b'=' {
            return None;
        }
        if b == b'\'' {
            saw_any = true;
            saw_quotes = true;
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != b'\'' {
                i += 1;
            }
            if i >= bytes.len() {
                return None;
            }
            word.push_str(&String::from_utf8_lossy(&bytes[start..i]));
            i += 1;
            continue;
        }
        if b == b'"' {
            saw_any = true;
            saw_quotes = true;
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                let c = bytes[i];
                // Disallow `\`, backticks, `$(`, and `${` inside double quotes.
                if c == b'\\' || c == b'`' {
                    return None;
                }
                if c == b'$' && matches!(bytes.get(i + 1), Some(b'(' | b'{')) {
                    return None;
                }
                word.push(c as char);
                i += 1;
            }
            if i >= bytes.len() {
                return None;
            }
            i += 1;
            continue;
        }
        if b == b'$' {
            // Only plain `$NAME` variable expansion (`[A-Za-z_][A-Za-z0-9_]*`).
            // Rejects `$(...)`, `${...}`, `$'...'`, `$"..."`, `$((...))`, `$1`, `$@`, etc.
            let &first = bytes.get(i + 1)?;
            if !(first.is_ascii_alphabetic() || first == b'_') {
                return None;
            }
            saw_any = true;
            word.push('$');
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                word.push(bytes[i] as char);
                i += 1;
            }
            continue;
        }
        if b == b'*' || b == b'?' {
            saw_any = true;
            unquoted_glob_positions.push(word.len());
            word.push(b as char);
            i += 1;
            continue;
        }
        // Allow literal git reflog/stash index suffix `@{<digits>}` (e.g. `stash@{0}`, `HEAD@{1}`):
        // contains only digits inside `{...}` (no `,`, no `..`), so bash/zsh/sh never brace-expand
        // or glob it.
        if b == b'@' && bytes.get(i + 1) == Some(&b'{') {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 2 && bytes.get(j) == Some(&b'}') {
                saw_any = true;
                for &ch in &bytes[i..=j] {
                    word.push(ch as char);
                }
                i = j + 1;
                continue;
            }
        }
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'_' | b'.' | b'/' | b'=' | b':' | b',' | b'@' | b'%' | b'+' | b'~' | b'-'
            )
        {
            saw_any = true;
            word.push(b as char);
            i += 1;
            continue;
        }
        // Any other unquoted character (`(`, `)`, `[`, `]`, `{`, `}`, `!`, `#`, `^`, `\`, `` ` ``,
        // etc.) is outside the simple subset.
        return None;
    }

    if !saw_any {
        return None;
    }

    // A'3 glob rule: every unquoted `*`/`?` must sit in the last path segment and that segment
    // must not begin with `.`.
    if !unquoted_glob_positions.is_empty() {
        if word.ends_with('/') {
            return None;
        }
        let last_slash = word.rfind('/');
        if let Some(slash_pos) = last_slash {
            if unquoted_glob_positions.iter().any(|&pos| pos < slash_pos) {
                return None;
            }
        }
        let last_seg = match last_slash {
            Some(slash_pos) => &word[slash_pos + 1..],
            None => word.as_str(),
        };
        if last_seg.starts_with('.') {
            return None;
        }
    }

    *idx = i;
    Some((word, saw_quotes))
}

/// Structural fail-closed syntax validator (A1): checks that every quote (`'...'`, `"..."`,
/// `$'...'`, `$"..."`), backtick, command/process substitution (`$(...)`, `<(...)`, `>(...)`),
/// and subshell `(...)` is properly balanced outside comments and escapes. Any unbalanced or
/// unclosed construct returns `false` so classification fails closed to `unknown` (101).
fn validate_shell_syntax(command: &str) -> bool {
    let bytes = command.as_bytes();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;
    let mut paren_depth: usize = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                if i + 1 >= bytes.len() {
                    return false;
                }
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
                i += 1;
                continue;
            }
            if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
                // Validate balanced inner `$(...)` inside double quotes.
                let mut depth = 1usize;
                let mut j = i + 2;
                let mut sq = false;
                let mut dq = false;
                while j < bytes.len() && depth > 0 {
                    let c = bytes[j];
                    if sq {
                        if c == b'\'' {
                            sq = false;
                        }
                        j += 1;
                        continue;
                    }
                    if !dq && c == b'$' && bytes.get(j + 1) == Some(&b'\'') {
                        match skip_ansi_c_single_quote(bytes, j) {
                            Some(end) => {
                                j = end;
                                continue;
                            }
                            None => return false,
                        }
                    }
                    if c == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if !dq && c == b'\'' {
                        sq = true;
                    } else if c == b'"' {
                        dq = !dq;
                    } else if !dq {
                        if c == b'(' {
                            depth += 1;
                        } else if c == b')' {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                    }
                    j += 1;
                }
                if depth != 0 || sq || dq {
                    return false;
                }
                i = j + 1;
                continue;
            }
            if b == b'`' {
                let mut j = i + 1;
                let mut closed = false;
                while j < bytes.len() {
                    if bytes[j] == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if bytes[j] == b'`' {
                        closed = true;
                        j += 1;
                        break;
                    }
                    j += 1;
                }
                if !closed {
                    return false;
                }
                i = j;
                continue;
            }
            i += 1;
            continue;
        }
        if in_backtick {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'`' {
                in_backtick = false;
            }
            i += 1;
            continue;
        }
        if is_comment_start(bytes, i) {
            i = skip_shell_comment(bytes, i);
            continue;
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            match skip_ansi_c_single_quote(bytes, i) {
                Some(end) => {
                    i = end;
                    continue;
                }
                None => return false,
            }
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'"') {
            in_double = true;
            i += 2;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        match b {
            b'\'' => {
                in_single = true;
                i += 1;
            }
            b'"' => {
                in_double = true;
                i += 1;
            }
            b'`' => {
                in_backtick = true;
                i += 1;
            }
            b'$' | b'<' | b'>' if bytes.get(i + 1) == Some(&b'(') => {
                paren_depth += 1;
                i += 2;
            }
            b'(' => {
                paren_depth += 1;
                i += 1;
            }
            b')' => {
                if paren_depth == 0 {
                    return false;
                }
                paren_depth -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    !in_single && !in_double && !in_backtick && paren_depth == 0
}

/// Extracts unique inner commands from `$(...)`, `` `...` ``, `<(...)`, and `>(...)` outside
/// single quotes, ANSI-C `$'...'` quotes, and comments, returning `(unique_inner_commands, exceeded_or_malformed)`.
/// Skips bare `pwd` (`$(pwd)` / `` `pwd` ``) which is expanded as `$PWD` during path resolution.
/// Sets `exceeded_or_malformed = true` on unbalanced quotes/brackets or when complexity bounds
/// are exceeded so callers fail closed to `unknown` (101).
fn extract_shell_substitutions(command: &str) -> (Vec<String>, bool) {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut exceeded_bounds = false;
    let bytes = command.as_bytes();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if !in_double && is_comment_start(bytes, i) {
            i = skip_shell_comment(bytes, i);
            continue;
        }
        if !in_double && b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            match skip_ansi_c_single_quote(bytes, i) {
                Some(end) => {
                    i = end;
                    continue;
                }
                None => return (out, true),
            }
        }
        if !in_double && b == b'$' && bytes.get(i + 1) == Some(&b'"') {
            in_double = true;
            i += 2;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = true;
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = !in_double;
            i += 1;
            continue;
        }
        // `$(...)`, `<(...)`, `>(...)`
        let is_paren_sub = ((b == b'$') || (!in_double && (b == b'<' || b == b'>')))
            && bytes.get(i + 1) == Some(&b'(');
        if is_paren_sub {
            let start = i + 2;
            let mut depth = 1usize;
            let mut max_depth = 1usize;
            let mut j = start;
            let mut sub_sq = false;
            let mut sub_dq = false;
            while j < bytes.len() && depth > 0 {
                let c = bytes[j];
                if sub_sq {
                    if c == b'\'' {
                        sub_sq = false;
                    }
                    j += 1;
                    continue;
                }
                if !sub_dq && c == b'$' && bytes.get(j + 1) == Some(&b'\'') {
                    match skip_ansi_c_single_quote(bytes, j) {
                        Some(end) => {
                            j = end;
                            continue;
                        }
                        None => return (out, true),
                    }
                }
                if c == b'\\' && j + 1 < bytes.len() {
                    j += 2;
                    continue;
                }
                if c == b'\'' && !sub_dq {
                    sub_sq = true;
                } else if c == b'"' {
                    sub_dq = !sub_dq;
                } else if !sub_dq {
                    if c == b'(' {
                        depth += 1;
                        if depth > max_depth {
                            max_depth = depth;
                        }
                    } else if c == b')' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                }
                j += 1;
            }
            if depth != 0 || max_depth > MAX_SHELL_RECURSION {
                exceeded_bounds = true;
            } else {
                let inner = command[start..j].trim();
                if !inner.is_empty() && inner != "pwd" && seen.insert(inner.to_owned()) {
                    if out.len() >= MAX_SUBSTITUTIONS_PER_LEVEL {
                        exceeded_bounds = true;
                    } else {
                        out.push(inner.to_owned());
                    }
                }
            }
            i = if j < bytes.len() { j + 1 } else { j };
            continue;
        }
        // Backtick command substitution `` `...` ``
        if b == b'`' {
            let start = i + 1;
            let mut j = start;
            let mut closed = false;
            while j < bytes.len() {
                if bytes[j] == b'\\' && j + 1 < bytes.len() {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'`' {
                    closed = true;
                    break;
                }
                j += 1;
            }
            if !closed {
                return (out, true);
            }
            let inner = command[start..j].trim();
            if !inner.is_empty() && inner != "pwd" && seen.insert(inner.to_owned()) {
                if out.len() >= MAX_SUBSTITUTIONS_PER_LEVEL {
                    exceeded_bounds = true;
                } else {
                    out.push(inner.to_owned());
                }
            }
            i = if j < bytes.len() { j + 1 } else { j };
            continue;
        }
        i += 1;
    }
    if in_single || in_double {
        exceeded_bounds = true;
    }
    (out, exceeded_bounds)
}

/// Removes unquoted process substitutions (`>(...)` / `<(...)`, plus an immediately preceding
/// `>` / `>>` / `<` operator if it only feeds the process substitution) after their inner scripts
/// have already been extracted for classification.
fn strip_process_substitutions(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = String::with_capacity(segment.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q == b'"' && i + 1 < bytes.len() {
                out.push_str(&segment[i..i + 2]);
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            if let Some(end) = skip_ansi_c_single_quote(bytes, i) {
                out.push_str(&segment[i..end]);
                i = end;
                continue;
            }
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'"') {
            quote = Some(b'"');
            out.push_str("$\"");
            i += 2;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            out.push_str(&segment[i..i + 2]);
            i += 2;
            continue;
        }
        if b == b'\'' || b == b'"' {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if (b == b'>' || b == b'<') && bytes.get(i + 1) == Some(&b'(') {
            // Trim trailing `>` / `>>` / `<` feeding this process substitution (e.g. `> >(...)`).
            let trimmed = out.trim_end();
            if let Some(without_op) = trimmed
                .strip_suffix(">>")
                .or_else(|| trimmed.strip_suffix('>'))
                .or_else(|| trimmed.strip_suffix('<'))
            {
                out.truncate(without_op.len());
            }
            let mut depth = 1usize;
            let mut j = i + 2;
            while j < bytes.len() && depth > 0 {
                match bytes[j] {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            i = j;
            continue;
        }
        out.push(b as char);
        i += 1;
    }
    out
}

/// Splits a shell command into top-level segments separated by `;`, `&&`, `||`, `|`, `|&`, lone `&`,
/// or `\n` outside quotes (`'...'`, `"..."`, `$'...'`, `$"..."`), comments, and nested substitutions,
/// recording whether each segment is a pipe RHS and whether any lone `&` background operator was seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegmentSep {
    Start,
    And,  // &&
    Or,   // ||
    Semi, // ; or \n or &
    Pipe, // | or |&
}

struct ShellSegment {
    text: String,
    sep_before: SegmentSep,
}

impl ShellSegment {
    fn is_pipe_rhs(&self) -> bool {
        self.sep_before == SegmentSep::Pipe
    }
}

fn trim_shell_ws(s: &str) -> &str {
    s.trim_matches([' ', '\t', '\n'])
}

fn split_shell_segments(command: &str) -> (Vec<ShellSegment>, bool) {
    let mut out = Vec::new();
    let bytes = command.as_bytes();
    let mut start = 0usize;
    let mut quote: Option<u8> = None;
    let mut paren_depth: usize = 0;
    let mut in_backtick = false;
    let mut next_sep = SegmentSep::Start;
    let mut saw_background_amp = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q == b'"' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if in_backtick {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'`' {
                in_backtick = false;
            }
            i += 1;
            continue;
        }
        if is_comment_start(bytes, i) {
            if paren_depth == 0 {
                let seg = trim_shell_ws(&command[start..i]);
                if !seg.is_empty() {
                    out.push(ShellSegment {
                        text: seg.to_owned(),
                        sep_before: next_sep,
                    });
                }
                next_sep = SegmentSep::Semi;
                i = skip_shell_comment(bytes, i);
                start = i;
                continue;
            }
            i = skip_shell_comment(bytes, i);
            continue;
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            if let Some(end) = skip_ansi_c_single_quote(bytes, i) {
                i = end;
                continue;
            }
            break;
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'"') {
            quote = Some(b'"');
            i += 2;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        match b {
            b'\'' | b'"' => {
                quote = Some(b);
                i += 1;
            }
            b'`' => {
                in_backtick = true;
                i += 1;
            }
            // Skip `$(...)`, `<(...)`, `>(...)` so inner `;` / `|` don't split the outer command.
            b'$' | b'<' | b'>' if bytes.get(i + 1) == Some(&b'(') => {
                paren_depth += 1;
                i += 2;
            }
            b'(' if paren_depth > 0 => {
                paren_depth += 1;
                i += 1;
            }
            b')' if paren_depth > 0 => {
                paren_depth -= 1;
                i += 1;
            }
            // `>|`, `>&`, `<&`, `&>` are redirections, NOT command separators!
            b'>' if paren_depth == 0 && matches!(bytes.get(i + 1), Some(&b'|') | Some(&b'&')) => {
                i += 2;
            }
            b'<' if paren_depth == 0 && bytes.get(i + 1) == Some(&b'&') => {
                i += 2;
            }
            b'&' if paren_depth == 0 && bytes.get(i + 1) == Some(&b'>') => {
                i += 2;
            }
            b';' | b'\n' if paren_depth == 0 => {
                let seg = trim_shell_ws(&command[start..i]);
                if !seg.is_empty() {
                    out.push(ShellSegment {
                        text: seg.to_owned(),
                        sep_before: next_sep,
                    });
                }
                next_sep = SegmentSep::Semi;
                i += 1;
                start = i;
            }
            b'|' if paren_depth == 0 => {
                let seg = trim_shell_ws(&command[start..i]);
                if !seg.is_empty() {
                    out.push(ShellSegment {
                        text: seg.to_owned(),
                        sep_before: next_sep,
                    });
                }
                if bytes.get(i + 1) == Some(&b'|') {
                    next_sep = SegmentSep::Or;
                    i += 2;
                } else if bytes.get(i + 1) == Some(&b'&') {
                    // Bash `|&` pipes both stdout and stderr.
                    next_sep = SegmentSep::Pipe;
                    i += 2;
                } else {
                    next_sep = SegmentSep::Pipe;
                    i += 1;
                }
                start = i;
            }
            b'&' if paren_depth == 0 && bytes.get(i + 1) == Some(&b'&') => {
                let seg = trim_shell_ws(&command[start..i]);
                if !seg.is_empty() {
                    out.push(ShellSegment {
                        text: seg.to_owned(),
                        sep_before: next_sep,
                    });
                }
                next_sep = SegmentSep::And;
                i += 2;
                start = i;
            }
            b'&' if paren_depth == 0 && is_lone_background_amp(bytes, i) => {
                let seg = trim_shell_ws(&command[start..i]);
                if !seg.is_empty() {
                    out.push(ShellSegment {
                        text: seg.to_owned(),
                        sep_before: next_sep,
                    });
                }
                saw_background_amp = true;
                next_sep = SegmentSep::Semi;
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    let tail = trim_shell_ws(&command[start..]);
    if !tail.is_empty() {
        out.push(ShellSegment {
            text: tail.to_owned(),
            sep_before: next_sep,
        });
    }
    (out, saw_background_amp)
}

/// Strips leading/trailing shell grouping delimiters (`(`, `)`, `{`, `}`, `!`) and control-flow
/// keywords (`if`, `then`, `elif`, `else`, `fi`, `do`, `done`, `while`, `until`, `coproc`, `esac`).
fn strip_shell_group_tokens(segment: &str) -> String {
    let mut s = trim_shell_ws(segment);
    loop {
        let before = s;
        // Strip leading `(`, `{`, `!`
        if let Some(rest) = s.strip_prefix('(') {
            s = rest.trim_start();
            continue;
        }
        if let Some(rest) = s.strip_prefix('{') {
            if rest.is_empty() || rest.as_bytes().first().is_some_and(|&b| is_shell_ws(b)) {
                s = rest.trim_start_matches([' ', '\t', '\n']);
                continue;
            }
        }
        if let Some(rest) = s.strip_prefix('!') {
            if rest.is_empty() || rest.as_bytes().first().is_some_and(|&b| is_shell_ws(b)) {
                s = rest.trim_start_matches([' ', '\t', '\n']);
                continue;
            }
        }
        // Strip leading shell keywords followed by whitespace.
        for kw in [
            "then", "do", "else", "elif", "if", "while", "until", "coproc",
        ] {
            if let Some(rest) = s.strip_prefix(kw) {
                if rest.as_bytes().first().is_some_and(|&b| is_shell_ws(b)) {
                    s = rest.trim_start_matches([' ', '\t', '\n']);
                    break;
                }
            }
        }
        // Strip trailing `)`, `}`, `&`, and closing keywords preceded by whitespace (or alone).
        if let Some(rest) = s.strip_suffix(')') {
            // Only strip a trailing `)` that closes an outer subshell, not `$(...)` or `foo()`.
            let open_count = rest.bytes().filter(|&b| b == b'(').count();
            let close_count = rest.bytes().filter(|&b| b == b')').count();
            if close_count >= open_count {
                s = rest.trim_end();
                continue;
            }
        }
        if let Some(rest) = s.strip_suffix('}') {
            let open_count = rest.bytes().filter(|&b| b == b'{').count();
            let close_count = rest.bytes().filter(|&b| b == b'}').count();
            if close_count >= open_count {
                s = rest.trim_end();
                continue;
            }
        }
        if let Some(rest) = s.strip_suffix('&') {
            if !rest.ends_with('&') && !rest.ends_with('>') && !rest.ends_with('|') {
                s = rest.trim_end();
                continue;
            }
        }
        for kw in ["fi", "done", "esac"] {
            if s == kw {
                s = "";
                break;
            }
            if let Some(rest) = s.strip_suffix(kw) {
                if rest.ends_with(char::is_whitespace) {
                    s = rest.trim_end();
                    break;
                }
            }
        }
        if s == before {
            break;
        }
    }
    s.to_owned()
}

/// Returns true for a pure loop header segment like `for f in a b` (whose body is in the next
/// `do ...` segment, and whose substitutions were already extracted).
fn is_shell_loop_header(segment: &str) -> bool {
    let mut parts = segment.split_whitespace();
    let Some(first) = parts.next() else {
        return false;
    };
    if first == "for" {
        let _var = parts.next();
        return matches!(parts.next(), Some("in") | None);
    }
    false
}

/// Pure stdin-only read-only pipeline filters (no file operands, no output flags).
fn is_safe_stdin_pipeline_filter(argv: &[String]) -> bool {
    let words: Vec<&str> = argv.iter().map(String::as_str).collect();
    let decimal = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match words.as_slice() {
        ["head" | "tail"] => true,
        ["head" | "tail", count] => count.strip_prefix('-').is_some_and(decimal),
        ["head" | "tail", "-n", count] => decimal(count),
        ["wc", flags @ ..] => flags
            .iter()
            .all(|f| matches!(*f, "-l" | "-w" | "-c" | "-m")),
        ["sort", flags @ ..] => flags
            .iter()
            .all(|f| matches!(*f, "-n" | "-r" | "-u" | "-f")),
        ["uniq", flags @ ..] => flags.iter().all(|f| matches!(*f, "-c" | "-d" | "-u")),
        ["cut", "-f" | "-c", n] => decimal(n),
        ["tr", from, to] => [from, to]
            .iter()
            .all(|s| !s.is_empty() && !s.starts_with('-')),
        ["sed", "-n", address] => address.strip_suffix('p').is_some_and(decimal),
        ["awk", script] => script
            .strip_prefix("{print $")
            .and_then(|s| s.strip_suffix('}'))
            .is_some_and(decimal),
        ["jq", filter] => filter
            .strip_prefix('.')
            .is_some_and(|s| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')),
        _ => false,
    }
}

/// Parsed single command segment with redirections separated cleanly from argv.
struct ParsedSegment {
    argv: Vec<String>,
    argv_starts_with_var: Vec<bool>,
    argv_starts_with_glob: Vec<bool>,
    output_targets: Vec<String>,
    input_targets: Vec<String>,
    here_string: Option<String>,
    /// True if the first command word (after leading env assignments) used non-literal shell
    /// syntax (`$'...'`, `$VAR`, `$(...)`, backticks), which must classify as `unknown` (101).
    cmd0_is_dynamic: bool,
}

struct RawShellToken {
    text: String,
    is_op: bool,
    has_dynamic_syntax: bool,
    starts_with_var: bool,
    starts_with_glob: bool,
}

/// Matches an unquoted redirection operator at the start of `rest`, including fd-prefixed forms
/// like `1<>`, `3>`, `0<`, `2>&1`, `3<&0`, `<>`, `<<<`, `>|`, `&>|`, and bash/zsh `>&WORD`.
fn match_redirect_op(rest: &str, at_token_start: bool) -> Option<&str> {
    if at_token_start {
        // Optional leading ASCII fd digits (e.g. `0<`, `1<>`, `2>&1`, `3>`).
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 && digits <= 3 {
            let after = &rest[digits..];
            for op in [">>&", ">&", "<&", "<>", ">>", ">|", ">", "<"] {
                if let Some(after_op) = after.strip_prefix(op) {
                    if matches!(op, ">&" | "<&") {
                        let fd_len = after_op
                            .bytes()
                            .take_while(|b| b.is_ascii_digit() || *b == b'-')
                            .count();
                        if fd_len > 0
                            && after_op
                                .as_bytes()
                                .get(fd_len)
                                .is_none_or(|b| is_shell_ws(*b) || matches!(*b, b';' | b'&' | b'|'))
                        {
                            return Some(&rest[..digits + op.len() + fd_len]);
                        }
                    }
                    return Some(&rest[..digits + op.len()]);
                }
            }
        }
    }
    // Unprefixed `>&` followed by pure digits or `-` (e.g. `>&2`, `>&-`) is an fd dup;
    // `>&WORD` with a non-numeric target (e.g. `>&~/.zshrc`, `>& ~/.zshrc`) is a file redirect.
    if let Some(after_op) = rest.strip_prefix(">&") {
        let fd_len = after_op
            .bytes()
            .take_while(|b| b.is_ascii_digit() || *b == b'-')
            .count();
        if fd_len > 0
            && after_op
                .as_bytes()
                .get(fd_len)
                .is_none_or(|b| is_shell_ws(*b) || matches!(*b, b';' | b'&' | b'|'))
        {
            return Some(&rest[..2 + fd_len]);
        }
        return Some(">&");
    }
    ["&>>", "&>|", "&>", "<<<", "<>", ">>", ">|", ">", "<"]
        .iter()
        .find(|&&op| rest.starts_with(op))
        .copied()
}

/// Tokenizes a shell segment while preserving unquoted redirection operators (`<<<`, `<>`, `1<>`,
/// `>|`, `&>|`, `>>`, `>`, `<`, `0<`, `3>`, `&>`, etc.) and recording whether each token used
/// dynamic shell syntax (`$'...'`, `$`, `` ` ``).
fn split_tokens_with_redirects(segment: &str) -> Vec<RawShellToken> {
    let mut out = Vec::new();
    let bytes = segment.as_bytes();
    let mut i = 0usize;
    let mut cur = String::new();
    let mut has_token = false;
    let mut tok_dynamic = false;
    let mut tok_starts_var = false;
    let mut tok_starts_glob = false;

    let flush = |out: &mut Vec<RawShellToken>,
                 cur: &mut String,
                 has_token: &mut bool,
                 tok_dynamic: &mut bool,
                 tok_starts_var: &mut bool,
                 tok_starts_glob: &mut bool| {
        if *has_token {
            out.push(RawShellToken {
                text: std::mem::take(cur),
                is_op: false,
                has_dynamic_syntax: *tok_dynamic,
                starts_with_var: *tok_starts_var,
                starts_with_glob: *tok_starts_glob,
            });
            *has_token = false;
            *tok_dynamic = false;
            *tok_starts_var = false;
            *tok_starts_glob = false;
        }
    };

    while i < bytes.len() {
        let b = bytes[i];
        if is_shell_ws(b) {
            flush(
                &mut out,
                &mut cur,
                &mut has_token,
                &mut tok_dynamic,
                &mut tok_starts_var,
                &mut tok_starts_glob,
            );
            i += 1;
            continue;
        }
        // ANSI-C quoting `$'...'` (e.g. `$'\x72m'`) -> dynamic/non-literal syntax!
        if b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            has_token = true;
            tok_dynamic = true;
            cur.push_str("$'");
            i += 2;
            while i < bytes.len() && bytes[i] != b'\'' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    cur.push(bytes[i] as char);
                    cur.push(bytes[i + 1] as char);
                    i += 2;
                    continue;
                }
                cur.push(bytes[i] as char);
                i += 1;
            }
            if i < bytes.len() {
                cur.push('\'');
                i += 1;
            }
            continue;
        }
        // Locale double-quoting `$"..."`
        if b == b'$' && bytes.get(i + 1) == Some(&b'"') {
            has_token = true;
            tok_dynamic = true;
            i += 2;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let next = bytes[i + 1];
                    if matches!(next, b'"' | b'\\' | b'$' | b'`') {
                        cur.push(next as char);
                        i += 2;
                        continue;
                    }
                }
                cur.push(bytes[i] as char);
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }
        // Unquoted `#` at start of word starts a comment to end of line.
        if !has_token && b == b'#' {
            i = skip_shell_comment(bytes, i);
            continue;
        }
        if b == b'\'' {
            has_token = true;
            i += 1;
            while i < bytes.len() && bytes[i] != b'\'' {
                cur.push(bytes[i] as char);
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }
        if b == b'"' {
            has_token = true;
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let next = bytes[i + 1];
                    if matches!(next, b'"' | b'\\' | b'$' | b'`') {
                        cur.push(next as char);
                        i += 2;
                        continue;
                    }
                }
                if bytes[i] == b'$' || bytes[i] == b'`' {
                    if cur.is_empty() {
                        tok_starts_var = true;
                    }
                    tok_dynamic = true;
                }
                cur.push(bytes[i] as char);
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            has_token = true;
            cur.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        // Check unquoted redirection operators (longest match first).
        let rest = &segment[i..];
        if let Some(op) = match_redirect_op(rest, !has_token) {
            flush(
                &mut out,
                &mut cur,
                &mut has_token,
                &mut tok_dynamic,
                &mut tok_starts_var,
                &mut tok_starts_glob,
            );
            out.push(RawShellToken {
                text: op.to_owned(),
                is_op: true,
                has_dynamic_syntax: false,
                starts_with_var: false,
                starts_with_glob: false,
            });
            i += op.len();
            continue;
        }
        // H8: Decide whether a word starts with an expansion (variable or glob) AFTER quote
        // removal (i.e. when `cur.is_empty()`), so empty quote pairs (`""$_`, `''$_`, `"""$_"`,
        // `""*`, `''*`, `[-]*`, `[!a]*`) cannot disguise a leading expansion.
        if cur.is_empty() {
            if b == b'$' || b == b'`' {
                tok_starts_var = true;
            } else if matches!(b, b'*' | b'?' | b'[') {
                tok_starts_glob = true;
            }
        }
        if b == b'$' || b == b'`' {
            tok_dynamic = true;
        }
        has_token = true;
        cur.push(b as char);
        i += 1;
    }
    flush(
        &mut out,
        &mut cur,
        &mut has_token,
        &mut tok_dynamic,
        &mut tok_starts_var,
        &mut tok_starts_glob,
    );
    out
}

/// Extracts output redirection targets (`>`, `>>`, `>|`, `<>`, `1<>`, `1>`, `&>`, etc.), input
/// redirection targets (`<`, `0<`, `<>`, `1<>`), here-strings (`<<<`), and flags dynamic `argv[0]`.
fn parse_segment_redirects(segment: &str) -> ParsedSegment {
    let raw_tokens = split_tokens_with_redirects(segment);
    let mut argv = Vec::new();
    let mut argv_dynamic = Vec::new();
    let mut argv_starts_with_var = Vec::new();
    let mut argv_starts_with_glob = Vec::new();
    let mut output_targets = Vec::new();
    let mut input_targets = Vec::new();
    let mut here_string = None;

    let mut i = 0;
    while i < raw_tokens.len() {
        let tok = &raw_tokens[i];
        if tok.is_op {
            let op = tok.text.as_str();
            let op_core = op.trim_start_matches(|c: char| c.is_ascii_digit());
            // Pure fd duplication like `2>&1`, `1>&2`, `3<&0` -> no file target.
            if (op_core.starts_with(">&") || op_core.starts_with("<&")) && op_core.len() > 2 {
                i += 1;
                continue;
            }
            match op_core {
                "<<<" => {
                    if let Some(val) = raw_tokens.get(i + 1) {
                        here_string = Some(val.text.clone());
                        i += 2;
                        continue;
                    }
                }
                "<>" => {
                    if let Some(target) = raw_tokens.get(i + 1) {
                        if target.text != "/dev/null" && !target.text.starts_with('&') {
                            input_targets.push(target.text.clone());
                            output_targets.push(target.text.clone());
                        }
                        i += 2;
                        continue;
                    }
                }
                "<" => {
                    if let Some(target) = raw_tokens.get(i + 1) {
                        if target.text != "/dev/null" && !target.text.starts_with('&') {
                            input_targets.push(target.text.clone());
                        }
                        i += 2;
                        continue;
                    }
                }
                ">" | ">>" | ">|" | "&>" | "&>>" | "&>|" | ">&" => {
                    if let Some(target) = raw_tokens.get(i + 1) {
                        let is_fd_target = op_core == ">&"
                            && !target.text.is_empty()
                            && target.text.bytes().all(|b| b.is_ascii_digit() || b == b'-');
                        if !is_fd_target
                            && !matches!(
                                target.text.as_str(),
                                "/dev/null" | "/dev/stdout" | "/dev/stderr"
                            )
                            && !target.text.starts_with('&')
                        {
                            output_targets.push(target.text.clone());
                        }
                        i += 2;
                        continue;
                    }
                }
                _ => {}
            }
        }
        argv.push(tok.text.clone());
        argv_dynamic.push(tok.has_dynamic_syntax);
        argv_starts_with_var.push(tok.starts_with_var);
        argv_starts_with_glob.push(tok.starts_with_glob);
        i += 1;
    }

    // Check whether the first command word (after leading `KEY=VAL` assignments) is dynamic.
    let mut cmd_idx = 0usize;
    while cmd_idx + 1 < argv.len() && is_env_assignment(&argv[cmd_idx]) {
        cmd_idx += 1;
    }
    let cmd0_is_dynamic = argv_dynamic.get(cmd_idx).copied().unwrap_or(false);

    ParsedSegment {
        argv,
        argv_starts_with_var,
        argv_starts_with_glob,
        output_targets,
        input_targets,
        here_string,
        cmd0_is_dynamic,
    }
}

fn classify_bash(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    command: &str,
    resolver: &dyn LevelResolver,
) -> Classification {
    classify_bash_depth(matrix, ctx, command, resolver, 0)
}

/// Evaluates env assignments (prefix `VAR=val cmd`, `env VAR=val cmd`, `export VAR=val`) against
/// the harmless allowlist: any non-allowlisted variable raises the floor to at least `shell.run` (85),
/// git code-execution variables raise to `fs.write.git_hooks` (90), and command-valued variables
/// (`GIT_EXTERNAL_DIFF`, `GIT_PAGER`, `GIT_EDITOR`, `PAGER`, `EDITOR`, `PROMPT_COMMAND`, etc.)
/// have their values classified recursively as commands.
fn evaluate_env_assignments(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    assignments: &[(String, String)],
    elevated: bool,
    resolver: &dyn LevelResolver,
    depth: usize,
) -> Option<Classification> {
    let mut best: Option<Classification> = None;
    let mut consider = |c: Classification| {
        if best.as_ref().is_none_or(|b| c.level > b.level) {
            best = Some(c);
        }
    };
    for (name, val) in assignments {
        if is_harmless_env_var(name) {
            continue;
        }
        if is_git_code_exec_env_var(name) {
            if let Some(act) = matrix.action_by_id("fs.write.git_hooks") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    elevated,
                    true,
                ));
            } else {
                consider(bash_fallback(matrix, ctx, resolver, elevated, true, 0, 1));
            }
        } else {
            consider(bash_fallback(matrix, ctx, resolver, elevated, true, 0, 1));
        }
        if is_command_value_env_var(name) && !val.trim().is_empty() {
            let mut val_cls = classify_bash_depth(matrix, ctx, val, resolver, depth + 1);
            val_cls.elevated |= elevated;
            val_cls.opaque_wrapper = true;
            if val_cls.elevated {
                val_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(val_cls);
        }
    }
    best
}

/// Extracts shell function definitions (`name() { body; }`, `name () { body; }`,
/// `function name { body; }`, `function name() { body; }`, or `( body )` bodies), returning
/// `(remaining_command, Vec<(fn_name, fn_body)>)` so function headers never misparse as
/// invocations (e.g. `cat () { rm -rf ../x; }; cat`).
fn extract_and_strip_function_defs(command: &str) -> (String, Vec<(String, String)>) {
    let bytes = command.as_bytes();
    let mut remaining = String::with_capacity(command.len());
    let mut defs = Vec::new();
    let mut i = 0usize;
    let mut at_stmt_start = true;
    let mut in_single = false;
    let mut in_double = false;

    let is_fn_ident_byte =
        |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':' | b'/');

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            remaining.push(b as char);
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if !in_double && b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            if let Some(end) = skip_ansi_c_single_quote(bytes, i) {
                remaining.push_str(&command[i..end]);
                at_stmt_start = false;
                i = end;
                continue;
            }
        }
        if b == b'\\' && i + 1 < bytes.len() {
            remaining.push(b as char);
            remaining.push(bytes[i + 1] as char);
            at_stmt_start = false;
            i += 2;
            continue;
        }
        if !in_double && b == b'\'' {
            in_single = true;
            at_stmt_start = false;
            remaining.push(b as char);
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = !in_double;
            at_stmt_start = false;
            remaining.push(b as char);
            i += 1;
            continue;
        }

        if !in_double && at_stmt_start {
            // Skip leading whitespace at statement boundary.
            let mut k = i;
            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            if let Some((fn_name, body, end_idx)) =
                try_parse_function_def(command, k, is_fn_ident_byte)
            {
                defs.push((fn_name, body));
                remaining.push_str(&command[i..k]);
                i = end_idx;
                at_stmt_start = true;
                continue;
            }
        }

        remaining.push(b as char);
        if !in_double {
            if matches!(b, b';' | b'\n' | b'&' | b'|') {
                at_stmt_start = true;
            } else if !b.is_ascii_whitespace() {
                at_stmt_start = false;
            }
        }
        i += 1;
    }

    (remaining, defs)
}

fn try_parse_function_def<F: Fn(u8) -> bool>(
    command: &str,
    start: usize,
    is_ident: F,
) -> Option<(String, String, usize)> {
    let bytes = command.as_bytes();
    let mut k = start;

    let mut has_function_kw = false;
    if command[k..].starts_with("function")
        && bytes.get(k + 8).is_some_and(|b| b.is_ascii_whitespace())
    {
        has_function_kw = true;
        k += 8;
        while k < bytes.len() && bytes[k].is_ascii_whitespace() {
            k += 1;
        }
    }

    let name_start = k;
    while k < bytes.len() && is_ident(bytes[k]) {
        k += 1;
    }
    if k == name_start {
        return None;
    }
    let fn_name = &command[name_start..k];
    if matches!(
        fn_name,
        "if" | "then"
            | "else"
            | "elif"
            | "fi"
            | "for"
            | "while"
            | "until"
            | "do"
            | "done"
            | "case"
            | "esac"
    ) {
        return None;
    }

    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
        k += 1;
    }

    let mut has_parens = false;
    if bytes.get(k) == Some(&b'(') {
        let mut p = k + 1;
        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if bytes.get(p) == Some(&b')') {
            has_parens = true;
            k = p + 1;
            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
        }
    }

    if !has_function_kw && !has_parens {
        return None;
    }

    let (open_ch, close_ch) = match bytes.get(k) {
        Some(&b'{') => (b'{', b'}'),
        Some(&b'(') => (b'(', b')'),
        _ => return None,
    };

    let body_start = k + 1;
    let mut j = body_start;
    let mut depth = 1usize;
    let mut sq = false;
    let mut dq = false;
    while j < bytes.len() && depth > 0 {
        let c = bytes[j];
        if sq {
            if c == b'\'' {
                sq = false;
            }
            j += 1;
            continue;
        }
        if c == b'\\' && j + 1 < bytes.len() {
            j += 2;
            continue;
        }
        if !dq && c == b'\'' {
            sq = true;
        } else if c == b'"' {
            dq = !dq;
        } else if !dq {
            if c == open_ch {
                depth += 1;
            } else if c == close_ch {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
        }
        j += 1;
    }
    if depth != 0 {
        return None;
    }
    let body = command[body_start..j].trim().to_owned();
    Some((fn_name.to_owned(), body, j + 1))
}

/// Extracts `case <word> in <pat>) <body> ;; ... esac` blocks, returning
/// `(remaining_command, branch_bodies, malformed)`. Any malformed/unclosed `case` block fails
/// closed to `unknown` (101).
fn extract_and_strip_case_blocks(command: &str) -> (String, Vec<String>, bool) {
    if !command.contains("case") {
        return (command.to_owned(), Vec::new(), false);
    }
    let bytes = command.as_bytes();
    let mut remaining = String::with_capacity(command.len());
    let mut bodies = Vec::new();
    let mut malformed = false;
    let mut i = 0usize;
    let mut at_stmt_start = true;
    let mut in_single = false;
    let mut in_double = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            remaining.push(b as char);
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if !in_double && b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            if let Some(end) = skip_ansi_c_single_quote(bytes, i) {
                remaining.push_str(&command[i..end]);
                at_stmt_start = false;
                i = end;
                continue;
            }
        }
        if b == b'\\' && i + 1 < bytes.len() {
            remaining.push(b as char);
            remaining.push(bytes[i + 1] as char);
            at_stmt_start = false;
            i += 2;
            continue;
        }
        if !in_double && b == b'\'' {
            in_single = true;
            at_stmt_start = false;
            remaining.push(b as char);
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = !in_double;
            at_stmt_start = false;
            remaining.push(b as char);
            i += 1;
            continue;
        }

        if !in_double && at_stmt_start {
            let mut k = i;
            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            if command[k..].starts_with("case")
                && bytes.get(k + 4).is_some_and(|c| c.is_ascii_whitespace())
            {
                match parse_case_block(command, k) {
                    Some((block_bodies, end_idx)) => {
                        bodies.extend(block_bodies);
                        remaining.push_str(&command[i..k]);
                        i = end_idx;
                        at_stmt_start = true;
                        continue;
                    }
                    None => {
                        malformed = true;
                        return (String::new(), bodies, malformed);
                    }
                }
            }
        }

        remaining.push(b as char);
        if !in_double {
            if matches!(b, b';' | b'\n' | b'&' | b'|') {
                at_stmt_start = true;
            } else if !b.is_ascii_whitespace() {
                at_stmt_start = false;
            }
        }
        i += 1;
    }

    (remaining, bodies, malformed)
}

fn parse_case_block(command: &str, start: usize) -> Option<(Vec<String>, usize)> {
    let bytes = command.as_bytes();
    // Skip `case <word> in` and scan `<word>` for embedded substitutions (H4).
    let word_start = start + 4;
    let mut i = word_start;
    let mut word_end = word_start;
    // Find word-bounded `in` outside quotes and `$(...)` substitutions.
    let mut sq = false;
    let mut dq = false;
    let mut word_sub_depth = 0usize;
    let mut found_in = false;
    while i < bytes.len() {
        let c = bytes[i];
        if sq {
            if c == b'\'' {
                sq = false;
            }
            i += 1;
            continue;
        }
        if c == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if !dq && c == b'\'' {
            sq = true;
            i += 1;
            continue;
        }
        if c == b'"' {
            dq = !dq;
            i += 1;
            continue;
        }
        if !dq && (c == b'$' || c == b'<' || c == b'>') && bytes.get(i + 1) == Some(&b'(') {
            word_sub_depth += 1;
            i += 2;
            continue;
        }
        if !dq && word_sub_depth > 0 {
            if c == b'(' {
                word_sub_depth += 1;
            } else if c == b')' {
                word_sub_depth -= 1;
            }
            i += 1;
            continue;
        }
        if !dq
            && word_sub_depth == 0
            && command[i..].starts_with("in")
            && (i == word_start || bytes[i - 1].is_ascii_whitespace())
            && bytes
                .get(i + 2)
                .is_some_and(|n| n.is_ascii_whitespace() || *n == b';')
        {
            word_end = i;
            i += 2;
            found_in = true;
            break;
        }
        i += 1;
    }
    if !found_in {
        return None;
    }

    let mut bodies = Vec::new();
    let (word_subs, word_overflow) = extract_shell_substitutions(&command[word_start..word_end]);
    if word_overflow {
        return None;
    }
    bodies.extend(word_subs);
    let mut nested_cases = 0usize;
    loop {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b';') {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        // Check for closing `esac`.
        if command[i..].starts_with("esac")
            && bytes.get(i + 4).is_none_or(|n| {
                n.is_ascii_whitespace() || matches!(*n, b';' | b'&' | b'|' | b')' | b'}')
            })
        {
            return Some((bodies, i + 4));
        }

        // Collect pattern up to `)` outside quotes/substitutions and scan it for substitutions (H4).
        let pat_start = i;
        let mut pat_end = pat_start;
        let mut pat_sq = false;
        let mut pat_dq = false;
        let mut pat_sub_depth = 0usize;
        let mut found_rparen = false;
        while i < bytes.len() {
            let c = bytes[i];
            if pat_sq {
                if c == b'\'' {
                    pat_sq = false;
                }
                i += 1;
                continue;
            }
            if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if !pat_dq && c == b'\'' {
                pat_sq = true;
                i += 1;
                continue;
            }
            if c == b'"' {
                pat_dq = !pat_dq;
                i += 1;
                continue;
            }
            if (c == b'$' || (!pat_dq && (c == b'<' || c == b'>')))
                && bytes.get(i + 1) == Some(&b'(')
            {
                pat_sub_depth += 1;
                i += 2;
                continue;
            }
            if pat_sub_depth > 0 {
                if c == b'(' {
                    pat_sub_depth += 1;
                } else if c == b')' {
                    pat_sub_depth -= 1;
                }
                i += 1;
                continue;
            }
            if !pat_dq && c == b')' {
                pat_end = i;
                i += 1;
                found_rparen = true;
                break;
            }
            i += 1;
        }
        if !found_rparen {
            return None;
        }
        let (pat_subs, pat_overflow) = extract_shell_substitutions(&command[pat_start..pat_end]);
        if pat_overflow {
            return None;
        }
        bodies.extend(pat_subs);

        // Collect branch body up to `;;`, `;&`, `;;&`, or top-level `esac`.
        let body_start = i;
        let mut b_sq = false;
        let mut b_dq = false;
        let mut sub_depth = 0usize;
        while i < bytes.len() {
            let c = bytes[i];
            if b_sq {
                if c == b'\'' {
                    b_sq = false;
                }
                i += 1;
                continue;
            }
            if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if !b_dq && c == b'\'' {
                b_sq = true;
                i += 1;
                continue;
            }
            if c == b'"' {
                b_dq = !b_dq;
                i += 1;
                continue;
            }
            if !b_dq {
                if (c == b'$' || c == b'<' || c == b'>') && bytes.get(i + 1) == Some(&b'(') {
                    sub_depth += 1;
                    i += 2;
                    continue;
                }
                if sub_depth > 0 {
                    if c == b'(' {
                        sub_depth += 1;
                    } else if c == b')' {
                        sub_depth -= 1;
                    }
                    i += 1;
                    continue;
                }
                if command[i..].starts_with("case")
                    && (i == body_start
                        || bytes[i - 1].is_ascii_whitespace()
                        || bytes[i - 1] == b';')
                    && bytes.get(i + 4).is_some_and(|n| n.is_ascii_whitespace())
                {
                    nested_cases += 1;
                    i += 4;
                    continue;
                }
                if command[i..].starts_with("esac")
                    && (i == body_start
                        || bytes[i - 1].is_ascii_whitespace()
                        || bytes[i - 1] == b';')
                    && bytes.get(i + 4).is_none_or(|n| {
                        n.is_ascii_whitespace() || matches!(*n, b';' | b'&' | b'|' | b')' | b'}')
                    })
                {
                    if nested_cases > 0 {
                        nested_cases -= 1;
                        i += 4;
                        continue;
                    }
                    let body = command[body_start..i].trim();
                    if !body.is_empty() {
                        bodies.push(body.to_owned());
                    }
                    return Some((bodies, i + 4));
                }
                if nested_cases == 0
                    && c == b';'
                    && matches!(bytes.get(i + 1), Some(&b';') | Some(&b'&'))
                {
                    let body = command[body_start..i].trim();
                    if !body.is_empty() {
                        bodies.push(body.to_owned());
                    }
                    i += if bytes.get(i + 1) == Some(&b';') && bytes.get(i + 2) == Some(&b'&') {
                        3
                    } else {
                        2
                    };
                    break;
                }
            }
            i += 1;
        }
    }
}

/// Strips inert quoted heredoc bodies (`<<'EOF'`, `<<"EOF"`, `<<\EOF`, `<<-'EOF'`) ONLY when the
/// header line invokes `cat` or `tee` without a pipe (so the body is pure written data with zero
/// shell expansion, e.g. `cat <<'EOF' > src/a.rs\nhello\nEOF` -> `fs.write` 25). Unquoted heredocs
/// (`<<EOF`, where `$(...)` expands) and interpreter heredocs (`bash <<'EOF'`, `python3 <<'EOF'`)
/// are NEVER stripped so their bodies stay classified.
fn strip_inert_quoted_heredocs(command: &str) -> String {
    if !command.contains("<<") || !command.contains('\n') {
        return command.to_owned();
    }
    let lines: Vec<&str> = command.split('\n').collect();
    let mut out_lines: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        if let Some((cleaned_header, delim, strip_tabs)) = parse_inert_quoted_heredoc_header(line) {
            // Find the matching closing delimiter line; if missing (malformed), leave untouched.
            let mut j = i + 1;
            let mut found = false;
            while j < lines.len() {
                let candidate = if strip_tabs {
                    lines[j].trim_start_matches('\t')
                } else {
                    lines[j]
                };
                if candidate.trim_end_matches('\r') == delim {
                    found = true;
                    break;
                }
                j += 1;
            }
            if found {
                out_lines.push(cleaned_header);
                i = j + 1;
                continue;
            }
        }
        out_lines.push(line.to_owned());
        i += 1;
    }
    out_lines.join("\n")
}

fn parse_inert_quoted_heredoc_header(line: &str) -> Option<(String, String, bool)> {
    // Never strip on pipelines (`cat <<'EOF' | sh`), compound lines (`;`/`&&`/`||`),
    // line continuations (`\` at EOL, H3), or process/command substitutions (`>(sh)`, `<(...)`, M2).
    let no_cr = line.trim_end_matches('\r');
    if no_cr.ends_with('\\')
        || line.contains('|')
        || line.contains(';')
        || line.contains("&&")
        || line.contains(">(")
        || line.contains("<(")
        || line.contains("$(")
        || line.contains('`')
    {
        return None;
    }
    let trimmed = line.trim();
    // Only pure data writers (`cat`, `tee`) with an explicit write destination (`>` or `tee <file>`).
    let first_word = trimmed.split_whitespace().next()?;
    let base = first_word.rsplit(['/', '\\']).next().unwrap_or(first_word);
    if !matches!(base, "cat" | "tee") {
        return None;
    }
    if base == "cat" && !trimmed.contains('>') {
        return None;
    }
    // Locate `<<` (NOT `<<<`) outside quotes.
    let bytes = line.as_bytes();
    let mut k = 0usize;
    let mut sq = false;
    let mut dq = false;
    let mut hd_start = None;
    while k + 1 < bytes.len() {
        let b = bytes[k];
        if sq {
            if b == b'\'' {
                sq = false;
            }
            k += 1;
            continue;
        }
        if b == b'\\' && k + 1 < bytes.len() {
            k += 2;
            continue;
        }
        if !dq && b == b'\'' {
            sq = true;
            k += 1;
            continue;
        }
        if b == b'"' {
            dq = !dq;
            k += 1;
            continue;
        }
        if !dq && b == b'<' && bytes[k + 1] == b'<' {
            if bytes.get(k + 2) == Some(&b'<') {
                k += 3;
                continue;
            }
            hd_start = Some(k);
            break;
        }
        k += 1;
    }
    let start = hd_start?;
    let mut p = start + 2;
    let strip_tabs = bytes.get(p) == Some(&b'-');
    if strip_tabs {
        p += 1;
    }
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if p >= bytes.len() {
        return None;
    }
    // Require a QUOTED delimiter (`'EOF'`, `"EOF"`, or `\EOF`) so bash performs zero expansion.
    let (delim, end) = match bytes[p] {
        b'\'' | b'"' => {
            let q = bytes[p];
            let d_start = p + 1;
            let mut d_end = d_start;
            while d_end < bytes.len() && bytes[d_end] != q {
                d_end += 1;
            }
            if d_end >= bytes.len() || d_end == d_start {
                return None;
            }
            (line[d_start..d_end].to_owned(), d_end + 1)
        }
        b'\\' => {
            let d_start = p + 1;
            let mut d_end = d_start;
            while d_end < bytes.len()
                && !bytes[d_end].is_ascii_whitespace()
                && !matches!(bytes[d_end], b'>' | b'<' | b';' | b'|' | b'&')
            {
                d_end += 1;
            }
            if d_end == d_start {
                return None;
            }
            (line[d_start..d_end].to_owned(), d_end)
        }
        _ => return None,
    };
    let mut cleaned = String::with_capacity(line.len());
    cleaned.push_str(&line[..start]);
    cleaned.push(' ');
    cleaned.push_str(&line[end..]);
    Some((cleaned, delim, strip_tabs))
}

/// Extracts literal stdout text when `seg` is `echo ...` or `printf ...` (with no output
/// redirection and no `-v` variable assignment) feeding a piped shell interpreter (`echo rm -rf ~ | sh`).
fn extract_literal_pipe_payload(matrix: &ActionMatrix, seg: &str) -> Option<String> {
    let parsed = parse_segment_redirects(seg);
    if !parsed.output_targets.is_empty() || parsed.cmd0_is_dynamic {
        return None;
    }
    let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
    let cmd0 = stripped
        .argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))?;
    match cmd0 {
        "echo" => {
            let mut i = 1usize;
            while i < stripped.argv.len() {
                let a = stripped.argv[i].as_str();
                if a.starts_with('-')
                    && a.len() > 1
                    && a[1..].bytes().all(|b| matches!(b, b'n' | b'e' | b'E'))
                {
                    i += 1;
                    continue;
                }
                break;
            }
            let payload = stripped.argv[i..].join(" ");
            (!payload.trim().is_empty()).then_some(payload)
        }
        "printf" => {
            if stripped
                .argv
                .iter()
                .skip(1)
                .any(|a| a == "-v" || a.starts_with("-v"))
            {
                return None;
            }
            let args: Vec<&str> = stripped
                .argv
                .iter()
                .skip(1)
                .skip_while(|a| *a == "--")
                .map(String::as_str)
                .collect();
            if args.is_empty() {
                return None;
            }
            // If `printf 'rm -rf ~'`, use args[0]; if `printf '%s\n' 'rm -rf ~'`, join args[1..].
            let payload = if args.len() == 1 {
                args[0].replace("\\n", "\n")
            } else {
                args[1..].join(" ")
            };
            (!payload.trim().is_empty()).then_some(payload)
        }
        _ => None,
    }
}

/// Returns true if `seg` invokes a shell interpreter reading commands from stdin (e.g. `| sh`, `| bash`).
fn is_stdin_shell_interpreter(matrix: &ActionMatrix, seg: &str) -> bool {
    let parsed = parse_segment_redirects(seg);
    let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
    let Some(first) = stripped
        .argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
    else {
        return false;
    };
    is_shell_binary(first) && stripped.opaque_inner_script.is_none()
}

fn classify_bash_depth(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    command: &str,
    resolver: &dyn LevelResolver,
    depth: usize,
) -> Classification {
    if ctx.is_path_budget_exceeded() {
        return unknown_classification(1);
    }
    let trimmed = trim_shell_ws(command);
    if trimmed.is_empty() {
        return bash_fallback(matrix, ctx, resolver, false, false, 0, 1);
    }
    // Per "never lower because of incomplete understanding", hitting a hard complexity cap
    // returns `unknown` (101) immediately so nothing past the cap can ever be hidden at 85.
    if depth > MAX_SHELL_RECURSION || trimmed.len() > MAX_BASH_COMMAND_BYTES {
        return unknown_classification(1);
    }
    // A' positive simple-subset gate: anything outside the strict simple subset (compound
    // keywords, subshells/groups, lone `&`, `|&`, substitutions, `${...}`, `$'...'`/`$"..."`,
    // heredocs/here-strings, non-last/dot-prefixed globs, exotic redirections, unquoted
    // metacharacters, or non-whitespace control bytes like `\r`/`\f`/`\v`) is floored at
    // `shell.run` (85) after deeper analysis runs so any 90/95/101 escalation still wins.
    let in_simple_subset = is_in_simple_subset(command);
    let heredoc_cleaned = strip_inert_quoted_heredocs(trimmed);
    let trimmed = trim_shell_ws(&heredoc_cleaned);

    let mut best: Option<Classification> = None;
    let mut consider = |c: Classification| {
        if best.as_ref().is_none_or(|b| c.level > b.level) {
            best = Some(c);
        }
    };

    // H5: If the command changes directory anywhere (`cd`, `pushd`, `popd`), hoisted parts
    // (function bodies, case bodies, substitutions, literal pipe payloads) must also be evaluated
    // under an unknown cwd so relative paths cannot collapse into `run`.
    let has_dir_change = command_contains_dir_change(trimmed);
    let mut sub_ctx = ctx.clone();
    sub_ctx.log_fallbacks = false;
    let unknown_cwd_ctx = if has_dir_change {
        let mut uc = sub_ctx.clone();
        uc.cwd = Some(PathBuf::from("/__tamma_outside_unknown__"));
        Some(uc)
    } else {
        None
    };

    // Extract and classify any shell function definitions (`name() { body; }`, `function name { ... }`).
    let (stripped_fns_cmd, fn_defs) = extract_and_strip_function_defs(trimmed);
    let mut defined_names: BTreeSet<String> = BTreeSet::new();
    for (fn_name, fn_body) in &fn_defs {
        defined_names.insert(fn_name.clone());
        consider(bash_fallback(matrix, ctx, resolver, false, true, 0, 1));
        if !fn_body.is_empty() {
            let mut body_cls = classify_bash_depth(matrix, &sub_ctx, fn_body, resolver, depth + 1);
            body_cls.opaque_wrapper = true;
            consider(body_cls);
            if let Some(ref uc) = unknown_cwd_ctx {
                let mut uc_cls = classify_bash_depth(matrix, uc, fn_body, resolver, depth + 1);
                uc_cls.opaque_wrapper = true;
                consider(uc_cls);
            }
        }
    }

    // Extract and classify any `case ... esac` branch bodies; malformed `case` returns `unknown` (101).
    let (stripped_case_cmd, case_bodies, case_malformed) =
        extract_and_strip_case_blocks(&stripped_fns_cmd);
    if case_malformed {
        return unknown_classification(1);
    }
    for body in &case_bodies {
        let body_cls = classify_bash_depth(matrix, &sub_ctx, body, resolver, depth + 1);
        consider(body_cls);
        if let Some(ref uc) = unknown_cwd_ctx {
            consider(classify_bash_depth(matrix, uc, body, resolver, depth + 1));
        }
    }

    let effective_cmd = stripped_case_cmd.trim();

    // Structural fail-closed check (A1): unbalanced quotes (`'`, `"`, `$'`, `$"`, `` ` ``) or
    // brackets (`$(...)`, `(...)`) return `unknown` (101) instead of falling through to a low match.
    if !validate_shell_syntax(effective_cmd) {
        return unknown_classification(1);
    }

    // Recursively classify any embedded `$(...)`, backticks, `<(...)`, or `>(...)` substitutions.
    let (substitutions, subs_exceeded) = extract_shell_substitutions(effective_cmd);
    if subs_exceeded {
        return unknown_classification(1);
    }

    let (segments, saw_background_amp) = split_shell_segments(effective_cmd);
    if segments.len() > MAX_BASH_SEGMENTS {
        return unknown_classification(u16::try_from(segments.len()).unwrap_or(u16::MAX));
    }
    if saw_background_amp {
        if let Some(act) = matrix.action_by_id("process.server") {
            consider(build_classification(
                matrix,
                act,
                resolver,
                MatchedBy::Rule,
                0,
                1,
                false,
                false,
            ));
        }
    }

    // Whole-command patterns that span pipes or backgrounding (e.g. `curl ... | sh`, `curl |& sh`,
    // `... &`, `HUSKY=0 ...`, `bash <(curl ...)`, `source <(curl ...)`).
    if let Some(whole) = match_whole_bash_rules(matrix, ctx, effective_cmd, resolver) {
        consider(whole);
    }
    // Also check each top-level pipeline after peeling shell group wrappers `( ... )`, `{ ...; }`,
    // and compound keywords so wrapping a pipeline in a subshell or group never lowers its level.
    for pipeline in split_shell_pipelines(effective_cmd) {
        let stripped = strip_shell_group_tokens(pipeline.trim_end_matches(';').trim());
        let stripped = stripped.trim_end_matches(';').trim();
        if !stripped.is_empty() && stripped != effective_cmd {
            if let Some(whole) = match_whole_bash_rules(matrix, ctx, stripped, resolver) {
                consider(whole);
            }
        }
    }

    // Classify literal stdin-to-shell pipes (`echo rm -rf ~ | sh`, `printf 'rm -rf ~' | bash`).
    for idx in 1..segments.len() {
        if segments[idx].is_pipe_rhs() && is_stdin_shell_interpreter(matrix, &segments[idx].text) {
            if let Some(payload) = extract_literal_pipe_payload(matrix, &segments[idx - 1].text) {
                consider(bash_fallback(matrix, ctx, resolver, false, true, 0, 1));
                let mut inner_cls =
                    classify_bash_depth(matrix, &sub_ctx, &payload, resolver, depth + 1);
                inner_cls.opaque_wrapper = true;
                consider(inner_cls);
                if let Some(ref uc) = unknown_cwd_ctx {
                    let mut uc_cls = classify_bash_depth(matrix, uc, &payload, resolver, depth + 1);
                    uc_cls.opaque_wrapper = true;
                    consider(uc_cls);
                }
            }
        }
    }

    for sub_cmd in substitutions {
        let sub_cls = classify_bash_depth(matrix, &sub_ctx, &sub_cmd, resolver, depth + 1);
        consider(sub_cls);
        if let Some(ref uc) = unknown_cwd_ctx {
            consider(classify_bash_depth(
                matrix,
                uc,
                &sub_cmd,
                resolver,
                depth + 1,
            ));
        }
    }

    let mut current_ctx = ctx.clone();
    current_ctx.log_fallbacks = false;
    // H7 / H18: Track candidate working directories reachable at this point in the command.
    // `cd` NEVER drops earlier cwds (`X || cd D && Y` can skip `cd D` when `X` succeeds), so
    // every `cd`/`pushd`/`popd` appends its resulting cwd(s) while keeping all prior cwds active.
    const MAX_ACTIVE_CWDS: usize = 8;
    let outside_unknown_cwd = Some(PathBuf::from("/__tamma_outside_unknown__"));
    let mut active_cwds: Vec<Option<PathBuf>> = vec![current_ctx.cwd.clone()];
    let mut part_count: u16 = 0;
    let mut any_elevated = false;
    let mut any_opaque = !fn_defs.is_empty();
    let mut total_unknown: u16 = 0;

    // Pre-clean non-empty segments so S1 can inspect trailing `git commit` / verified `git push` runs.
    let prepared_segments: Vec<(String, SegmentSep)> = segments
        .iter()
        .filter_map(|seg| {
            let seg_no_ps = strip_process_substitutions(&seg.text);
            let seg_clean = strip_shell_group_tokens(&seg_no_ps);
            if seg_clean.is_empty() || is_shell_loop_header(&seg_clean) {
                None
            } else {
                Some((seg_clean, seg.sep_before))
            }
        })
        .collect();

    // S1 (H17): After any segment that changes filesystem or git state, every later segment
    // floors at 85. The ONLY exception is a trailing run of `git commit ...` and/or a verified
    // `git push <configured-remote> tamma/...` (existing H9/H11 rules) when every earlier state
    // change was `git add` or `git commit`.
    let mut prior_mutated_general = false;
    let mut prior_git_stage_or_commit = false;
    let mut s1_in_trailing_git_run = false;

    let all_and_or_pipe = prepared_segments
        .iter()
        .all(|(_, sep)| matches!(sep, SegmentSep::Start | SegmentSep::And | SegmentSep::Pipe));
    let mut cd_count: usize = 0;

    for (seg_idx, (seg_clean, sep_before)) in prepared_segments.iter().enumerate() {
        let is_pipe_rhs = *sep_before == SegmentSep::Pipe;

        // Track `cd` / `pushd` / `popd` (including env prefixes, `env cd`, `--`, `-`, `~-`,
        // `builtin cd`, `command cd`, and redirects on `cd`).
        let mut probe_first = current_ctx.clone();
        probe_first.cwd = active_cwds.first().cloned().flatten();
        if let Some(cd_res) = try_apply_dir_change(seg_clean, &mut probe_first) {
            cd_count = cd_count.saturating_add(1);
            if prior_mutated_general || prior_git_stage_or_commit {
                any_opaque = true;
                consider(bash_fallback(
                    matrix,
                    ctx,
                    resolver,
                    any_elevated,
                    true,
                    0,
                    1,
                ));
            }
            let mut new_cwds = Vec::new();
            new_cwds.push(probe_first.cwd.clone());
            for old_cwd in active_cwds.iter().skip(1) {
                let mut probe = current_ctx.clone();
                probe.cwd = old_cwd.clone();
                if try_apply_dir_change(seg_clean, &mut probe).is_some()
                    && !new_cwds.contains(&probe.cwd)
                {
                    new_cwds.push(probe.cwd);
                }
            }
            // Classify any redirections attached directly to the `cd` segment under each old cwd.
            let mut cd_had_file_write = false;
            for old_cwd in &active_cwds {
                current_ctx.cwd = old_cwd.clone();
                for target in &cd_res.output_targets {
                    if target != "/dev/null" && target != "/dev/stdout" && target != "/dev/stderr" {
                        cd_had_file_write = true;
                        consider(classify_edit(matrix, &current_ctx, target, resolver));
                    }
                }
                for target in &cd_res.input_targets {
                    if target != "/dev/null" {
                        let rcls = classify_read(matrix, &current_ctx, target, resolver);
                        if rcls.level > 1 {
                            consider(rcls);
                        }
                    }
                }
            }
            if cd_had_file_write {
                prior_mutated_general = true;
            }
            // H18 + Round 15: Never drop prior cwds across `||`/`;`, env-prefixed `cd`, or when the
            // target is not a verified existing readable directory inside `run_root`. On a pure
            // `&&` chain into a verified existing readable in-run directory (e.g. `cd crates &&
            // cargo test && cd .. && git status`), advance cleanly so `cd ..` returns to `run_root`
            // without falsely evaluating `run_root/..`. Still collapse chains exceeding `MAX_ACTIVE_CWDS`.
            let can_advance_and_chain = all_and_or_pipe
                && cd_res.env_assignments.is_empty()
                && active_cwds.len() == 1
                && new_cwds.len() == 1
                && new_cwds[0].as_deref().is_some_and(|dir| {
                    let rp = ResolvedPath {
                        path: normalize_path(dir),
                        raw_joined: dir.to_path_buf(),
                        unplaceable: false,
                        expanded_raw: dir.to_string_lossy().into_owned(),
                    };
                    infer_path_scope(&rp, &current_ctx) == Some("run")
                        && std::fs::read_dir(dir).is_ok()
                });
            if can_advance_and_chain {
                active_cwds = new_cwds;
            } else {
                for nc in new_cwds {
                    if !active_cwds.contains(&nc) {
                        active_cwds.push(nc);
                    }
                }
            }
            if active_cwds.len() > MAX_ACTIVE_CWDS || cd_count > MAX_ACTIVE_CWDS {
                active_cwds = vec![outside_unknown_cwd.clone()];
            }
            current_ctx.cwd = active_cwds.last().cloned().flatten();
            if let Some(env_cls) = evaluate_env_assignments(
                matrix,
                &current_ctx,
                &cd_res.env_assignments,
                false,
                resolver,
                depth,
            ) {
                any_opaque |= env_cls.opaque_wrapper;
                consider(env_cls);
            }
            continue;
        }

        // S1 (H17): After any segment that changes filesystem or git state, every later segment
        // floors at `shell.run` (85), except a trailing run of `git commit ...` and/or a verified
        // `git push <configured-remote> tamma/...` when every earlier state change was `git add`
        // or `git commit`. Deeper analysis still runs so 90/95/101 escalations always win.
        let prior_state_change = prior_mutated_general || prior_git_stage_or_commit;
        if prior_state_change && !s1_in_trailing_git_run {
            let allowed_trailing_git = !prior_mutated_general
                && prior_git_stage_or_commit
                && is_s1_trailing_commit_or_verified_push_run(
                    matrix,
                    &prepared_segments[seg_idx..],
                    &current_ctx,
                    &active_cwds,
                );
            if allowed_trailing_git {
                s1_in_trailing_git_run = true;
            } else {
                any_opaque = true;
                consider(bash_fallback(
                    matrix,
                    ctx,
                    resolver,
                    any_elevated,
                    true,
                    0,
                    1,
                ));
            }
        }

        part_count = part_count.saturating_add(1);
        let mut seg_max_unknown: u16 = 0;
        for cand_cwd in &active_cwds {
            current_ctx.cwd = cand_cwd.clone();
            let seg_cls = classify_bash_segment(
                matrix,
                &current_ctx,
                seg_clean,
                is_pipe_rhs,
                &defined_names,
                resolver,
                depth,
            );
            any_elevated |= seg_cls.elevated;
            any_opaque |= seg_cls.opaque_wrapper;
            seg_max_unknown = seg_max_unknown.max(seg_cls.facts_unknown);
            consider(seg_cls);
        }
        total_unknown = total_unknown.saturating_add(seg_max_unknown);

        match classify_s1_segment_state_role(matrix, seg_clean) {
            SegmentStateRole::None => {}
            SegmentStateRole::GitAddOrCommit => prior_git_stage_or_commit = true,
            SegmentStateRole::Mutates => prior_mutated_general = true,
        }

        // Track side effects across compound segments:
        // 1. Links created by `ln` (`ln -s /tmp link && rm -rf link/important`, `ln ~/.zshrc h && echo x > h`)
        // 2. Alias names defined in this command (`alias ls='rm -rf ~'; ls`)
        // 3. `export VAR=val` env assignments carried to later commands (including `PWD`/`HOME`/`CDPATH` taint)
        let was_pwd_tainted = current_ctx.pwd_tainted;
        for cand_cwd in &active_cwds {
            current_ctx.cwd = cand_cwd.clone();
            record_segment_side_effects(
                matrix,
                seg_clean,
                &mut current_ctx,
                &mut defined_names,
                resolver,
                depth,
                &mut consider,
            );
        }
        if !was_pwd_tainted
            && current_ctx.pwd_tainted
            && !active_cwds.contains(&outside_unknown_cwd)
        {
            active_cwds.push(outside_unknown_cwd.clone());
        }
    }

    if ctx.is_path_budget_exceeded() {
        return unknown_classification(part_count.max(1));
    }
    drop(consider);
    if !in_simple_subset && best.as_ref().is_none_or(|b| b.level < 85) {
        any_opaque = true;
        best = Some(bash_fallback(
            matrix,
            ctx,
            resolver,
            any_elevated,
            true,
            total_unknown,
            part_count.max(1),
        ));
    }
    let mut winner = best.unwrap_or_else(|| {
        bash_fallback(
            matrix,
            ctx,
            resolver,
            any_elevated,
            any_opaque,
            total_unknown,
            part_count.max(1),
        )
    });
    winner.parts = part_count.max(1);
    winner.elevated |= any_elevated;
    winner.opaque_wrapper |= any_opaque;
    winner.facts_unknown = winner.facts_unknown.max(total_unknown);
    if winner.elevated {
        winner.traits.insert(ActionTrait::Elevated);
    }
    if winner.parts > 1 {
        winner.traits.insert(ActionTrait::Compound);
    }
    winner
}

/// Quick scan for whether a command string may invoke `cd`, `pushd`, or `popd` anywhere,
/// so hoisted parts (case/function bodies, substitutions, pipe payloads) are also evaluated under
/// an unknown cwd (H5).
fn command_contains_dir_change(command: &str) -> bool {
    let bytes = command.as_bytes();
    for kw in ["cd", "pushd", "popd"] {
        let kw_len = kw.len();
        let mut search = 0usize;
        while let Some(rel) = command[search..].find(kw) {
            let pos = search + rel;
            let before_ok = pos == 0
                || bytes[pos - 1].is_ascii_whitespace()
                || matches!(bytes[pos - 1], b';' | b'&' | b'|' | b'(' | b'{' | b'\n');
            let after_ok = bytes.get(pos + kw_len).is_none_or(|b| {
                b.is_ascii_whitespace() || matches!(*b, b';' | b'&' | b'|' | b')' | b'}' | b'\n')
            });
            if before_ok && after_ok {
                return true;
            }
            search = pos + kw_len;
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegmentStateRole {
    /// Does not mutate filesystem or git state (e.g. `cd`, `ls`, `cat`, `git status`, `echo` without file redirect).
    None,
    /// `git add` or `git commit` only (eligible as earlier state changes before a trailing
    /// `git commit` / verified `git push <configured-remote> tamma/...` run).
    GitAddOrCommit,
    /// Mutates filesystem or git state (file writes, redirects, create/move/copy/link/delete/chmod,
    /// `git rm`/`mv`/`checkout`/`switch`/`reset`/`stash`/`push`/`config` write/`remote` write/etc.).
    Mutates,
}

/// Peels simple git global flags to find the git subcommand name for S1 classification.
fn git_subcommand_name(argv: &[String]) -> Option<&str> {
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if matches!(
            a,
            "-C" | "-c"
                | "--git-dir"
                | "--work-tree"
                | "--namespace"
                | "--super-prefix"
                | "--config-env"
                | "--exec-path"
        ) {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        return Some(a);
    }
    None
}

/// Structural rule S1: returns whether a segment mutates filesystem or git state.
fn classify_s1_segment_state_role(matrix: &ActionMatrix, seg_clean: &str) -> SegmentStateRole {
    let parsed = parse_segment_redirects(seg_clean);
    let has_file_redirect = parsed
        .output_targets
        .iter()
        .any(|t| t != "/dev/null" && t != "/dev/stdout" && t != "/dev/stderr");
    if has_file_redirect {
        return SegmentStateRole::Mutates;
    }
    let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
    let Some(cmd0) = stripped
        .argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
    else {
        return SegmentStateRole::None;
    };

    if matches!(
        cmd0,
        "mkdir"
            | "touch"
            | "cp"
            | "mv"
            | "ln"
            | "install"
            | "rm"
            | "rmdir"
            | "unlink"
            | "shred"
            | "truncate"
            | "dd"
            | "tee"
            | "chmod"
            | "chown"
            | "chgrp"
            | "chflags"
            | "xattr"
            | "rsync"
            | "unzip"
            | "cpio"
            | "7z"
            | "zstd"
            | "gzip"
            | "bzip2"
            | "xz"
            | "split"
            | "patch"
            | "ditto"
            | "pax"
            | "mktemp"
            | "mkfifo"
            | "mknod"
            | "zip"
    ) {
        return SegmentStateRole::Mutates;
    }
    if matches!(cmd0, "tar" | "bsdtar" | "gtar") && !is_tar_list(cmd0, &stripped.argv) {
        return SegmentStateRole::Mutates;
    }
    if !extract_write_destinations(cmd0, &stripped.argv).is_empty() {
        return SegmentStateRole::Mutates;
    }
    if cmd0 == "sed" && sed_is_in_place(&stripped.argv) {
        return SegmentStateRole::Mutates;
    }
    if cmd0 == "find"
        && stripped.argv.iter().skip(1).any(|a| {
            matches!(
                a.as_str(),
                "-delete"
                    | "-exec"
                    | "-execdir"
                    | "-ok"
                    | "-okdir"
                    | "-fprint"
                    | "-fprint0"
                    | "-fprintf"
                    | "-fls"
            )
        })
    {
        return SegmentStateRole::Mutates;
    }
    if cmd0 == "git" {
        if let Some(sub) = git_subcommand_name(&stripped.argv) {
            match sub {
                "add" | "commit" => return SegmentStateRole::GitAddOrCommit,
                "rm" | "mv" | "checkout" | "switch" | "reset" | "stash" | "init" | "clone"
                | "worktree" | "apply" | "am" | "restore" | "clean" | "merge" | "rebase"
                | "cherry-pick" | "revert" | "pull" | "fetch" | "push" | "submodule"
                | "update-index" | "update-ref" | "symbolic-ref" | "gc" | "repack" | "prune"
                | "pack-refs" => {
                    return SegmentStateRole::Mutates;
                }
                "config" => {
                    let is_ro_flag = stripped.argv.iter().skip(2).any(|a| {
                        matches!(
                            a.as_str(),
                            "-l" | "--list"
                                | "--get"
                                | "--get-all"
                                | "--get-regexp"
                                | "--get-urlmatch"
                                | "--get-color"
                                | "--get-colorbool"
                        )
                    });
                    let has_mut_flag = stripped.argv.iter().skip(2).any(|a| {
                        matches!(
                            a.as_str(),
                            "--add"
                                | "--replace-all"
                                | "--unset"
                                | "--unset-all"
                                | "--rename-section"
                                | "--remove-section"
                                | "--edit"
                                | "-e"
                                | "--append"
                        )
                    });
                    let pos_count = stripped
                        .argv
                        .iter()
                        .skip(2)
                        .filter(|a| !a.starts_with('-'))
                        .count();
                    let readonly = !has_mut_flag && (is_ro_flag || pos_count <= 1);
                    if !readonly {
                        return SegmentStateRole::Mutates;
                    }
                }
                "remote" => {
                    let remote_mut = stripped.argv.iter().any(|a| {
                        matches!(
                            a.as_str(),
                            "add"
                                | "set-url"
                                | "rename"
                                | "remove"
                                | "rm"
                                | "prune"
                                | "set-head"
                                | "set-branches"
                        )
                    });
                    if remote_mut {
                        return SegmentStateRole::Mutates;
                    }
                }
                "branch" => {
                    let is_ro = stripped.argv.iter().skip(2).all(|a| {
                        matches!(
                            a.as_str(),
                            "--list"
                                | "-l"
                                | "-a"
                                | "--all"
                                | "-r"
                                | "--remotes"
                                | "-v"
                                | "-vv"
                                | "--verbose"
                                | "--show-current"
                        )
                    });
                    if !is_ro {
                        return SegmentStateRole::Mutates;
                    }
                }
                "hash-object" if stripped.argv.iter().any(|a| a == "-w") => {
                    return SegmentStateRole::Mutates;
                }
                _ => {}
            }
        }
    }
    SegmentStateRole::None
}

/// Structural rule S1 (H17) sole exception: returns true iff every segment in `trailing`
/// (with no file redirects and no opaque wrappers) is either `git commit ...` or a verified
/// `git push <configured-remote> tamma/...` satisfying the H9/H11 rules across all active cwds.
fn is_s1_trailing_commit_or_verified_push_run(
    matrix: &ActionMatrix,
    trailing: &[(String, SegmentSep)],
    current_ctx: &MatchContext,
    active_cwds: &[Option<PathBuf>],
) -> bool {
    if trailing.is_empty() {
        return false;
    }
    trailing.iter().all(|(seg_clean, _)| {
        is_s1_commit_or_verified_push_segment(matrix, seg_clean, current_ctx, active_cwds)
    })
}

fn is_s1_commit_or_verified_push_segment(
    matrix: &ActionMatrix,
    seg_clean: &str,
    current_ctx: &MatchContext,
    active_cwds: &[Option<PathBuf>],
) -> bool {
    let parsed = parse_segment_redirects(seg_clean);
    let has_input_read = parsed.input_targets.iter().any(|t| t != "/dev/null");
    let has_output_write = parsed
        .output_targets
        .iter()
        .any(|t| t != "/dev/null" && t != "/dev/stdout" && t != "/dev/stderr");
    if has_input_read || has_output_write {
        return false;
    }
    let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
    if stripped.opaque {
        return false;
    }
    let Some(cmd0) = stripped
        .argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
    else {
        return false;
    };
    if cmd0 != "git" {
        return false;
    }
    match stripped.argv.get(1).map(String::as_str) {
        Some("commit") => true,
        Some("push") => {
            let push = parse_git_push_args(&stripped.argv);
            if push.has_disallowed_flag
                || push.is_delete
                || push.has_force
                || push.repo_opt.is_some()
                || push.refspecs.is_empty()
                || !push
                    .refspecs
                    .iter()
                    .all(|r| refspec_targets_tamma_run_branch(r))
            {
                return false;
            }
            let Some(remote) = push.remote else {
                return false;
            };
            active_cwds.iter().all(|cand_cwd| {
                let mut probe = current_ctx.clone();
                probe.cwd = cand_cwd.clone();
                is_verified_configured_git_remote(remote, &probe)
            })
        }
        _ => false,
    }
}

/// Records links created by `ln`, alias names defined by `alias`, and env vars set by `export`
/// so later segments in the same compound command observe them accurately.
fn record_segment_side_effects<F: FnMut(Classification)>(
    matrix: &ActionMatrix,
    seg_clean: &str,
    current_ctx: &mut MatchContext,
    defined_names: &mut BTreeSet<String>,
    resolver: &dyn LevelResolver,
    depth: usize,
    consider: &mut F,
) {
    let parsed = parse_segment_redirects(seg_clean);
    let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
    let Some(cmd0) = stripped
        .argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
    else {
        return;
    };
    // LOW: Any assignment to `PWD`, `OLDPWD`, `HOME`, or `CDPATH` (bare `PWD=...`, `export`,
    // `declare`/`typeset`/`local`, or `printf -v`) taints the cwd/home model for all later
    // segments so `$PWD/...` or `~/...` deletes/writes escalate to 101 rather than staying at 85.
    let mut taint_var = |name: &str| {
        if matches!(name, "PWD" | "OLDPWD" | "CDPATH") {
            current_ctx.pwd_tainted = true;
            current_ctx.cwd = Some(PathBuf::from("/__tamma_outside_unknown__"));
        } else if name == "HOME" {
            current_ctx.home_tainted = true;
        }
    };
    for (k, _) in &stripped.env_assignments {
        taint_var(k);
    }
    if stripped.argv.len() == 1 {
        if let Some((k, _)) = split_env_assignment(&stripped.argv[0]) {
            taint_var(k);
        }
    }
    if matches!(
        cmd0,
        "export" | "declare" | "typeset" | "local" | "readonly"
    ) {
        for arg in stripped.argv.iter().skip(1) {
            if arg.starts_with('-') {
                continue;
            }
            if let Some((k, _)) = split_env_assignment(arg) {
                taint_var(k);
            }
        }
    }
    if cmd0 == "printf" {
        for (k, _) in extract_printf_var_assignments(&stripped.argv) {
            taint_var(&k);
        }
    }
    if cmd0 == "ln" {
        let cwd = current_ctx
            .cwd
            .as_deref()
            .or(current_ctx.run_root.as_deref());
        for dst in extract_ln_created_link_paths(&stripped.argv) {
            let resolved = resolve_logical_path(&dst, cwd, current_ctx.home_dir.as_deref());
            if !resolved.unplaceable {
                current_ctx.created_links.push(resolved.path);
            }
        }
    } else if cmd0 == "alias" {
        for arg in stripped.argv.iter().skip(1) {
            if !arg.starts_with('-') {
                if let Some((name, _)) = arg.split_once('=') {
                    if !name.is_empty() {
                        defined_names.insert(name.to_owned());
                    }
                }
            }
        }
    } else if cmd0 == "export" {
        let mut exported = Vec::new();
        for arg in stripped.argv.iter().skip(1) {
            if arg.starts_with('-') {
                continue;
            }
            if let Some((k, v)) = split_env_assignment(arg) {
                exported.push((k.to_owned(), v.to_owned()));
            }
        }
        if !exported.is_empty() {
            if let Some(env_cls) = evaluate_env_assignments(
                matrix,
                current_ctx,
                &exported,
                stripped.elevated,
                resolver,
                depth,
            ) {
                consider(env_cls);
            }
        }
    }
}

struct DirChangeResult {
    env_assignments: Vec<(String, String)>,
    output_targets: Vec<String>,
    input_targets: Vec<String>,
}

/// Tracks `cd`, `pushd`, `popd`, `builtin cd`, `command cd`, `env cd`, `VAR=val cd`, `cd -- <dir>`,
/// `cd -`, `cd ~-` across compound shell segments. Returns `Some(DirChangeResult)` if this segment
/// was a directory-change statement.
fn try_apply_dir_change(
    seg_clean: &str,
    current_ctx: &mut MatchContext,
) -> Option<DirChangeResult> {
    let parsed = parse_segment_redirects(seg_clean);
    let out_targets = parsed.output_targets;
    let in_targets = parsed.input_targets;
    let tokens = parsed.argv;
    if tokens.is_empty() {
        return None;
    }
    let mut i = 0usize;
    let mut stripped_envs: Vec<(String, String)> = Vec::new();
    let mut cdpath_non_empty = false;
    while i < tokens.len() {
        if let Some((k, v)) = split_env_assignment(&tokens[i]) {
            if i + 1 < tokens.len() {
                if k == "CDPATH" && !v.is_empty() {
                    cdpath_non_empty = true;
                }
                stripped_envs.push((k.to_owned(), v.to_owned()));
                i += 1;
                continue;
            }
        }
        match tokens[i].as_str() {
            "env" => {
                let mut probe = i + 1;
                let mut env_pairs = Vec::new();
                while probe < tokens.len()
                    && (tokens[probe].starts_with('-') || is_env_assignment(&tokens[probe]))
                {
                    if let Some((k, v)) = split_env_assignment(&tokens[probe]) {
                        if k == "CDPATH" && !v.is_empty() {
                            cdpath_non_empty = true;
                        }
                        env_pairs.push((k.to_owned(), v.to_owned()));
                        probe += 1;
                        continue;
                    }
                    let f = tokens[probe].as_str();
                    if matches!(f, "-S" | "--split-string") || f.starts_with("--split-string=") {
                        return None;
                    }
                    // B5: any `env` flag before `cd` floors at 85 via non-harmless sentinel env.
                    env_pairs.push(("_ENV_WRAPPER_FLAG".to_owned(), f.to_owned()));
                    probe += 1;
                    if f == "--" {
                        break;
                    }
                    if matches!(f, "-u" | "-C" | "-P" | "--unset" | "--chdir")
                        && probe < tokens.len()
                    {
                        probe += 1;
                    }
                }
                if probe >= tokens.len() {
                    return None;
                }
                stripped_envs.extend(env_pairs);
                i = probe;
            }
            "builtin" | "command" => {
                // B5: `cd` inside wrappers still updates cwd AND floors at 85.
                stripped_envs.push(("_CD_WRAPPER".to_owned(), tokens[i].clone()));
                if tokens[i] == "builtin" {
                    i += 1;
                    if tokens.get(i).map(String::as_str) == Some("--") {
                        i += 1;
                    }
                } else {
                    i += 1;
                    while i < tokens.len() && tokens[i].starts_with('-') {
                        let f = tokens[i].as_str();
                        if f == "-v" || f == "-V" {
                            return None;
                        }
                        i += 1;
                        if f == "--" {
                            break;
                        }
                    }
                }
            }
            _ => break,
        }
    }
    let cmd = tokens.get(i).map(String::as_str)?;
    if !matches!(cmd, "cd" | "pushd" | "popd") {
        return None;
    }
    let pin_outside = |ctx: &mut MatchContext| {
        ctx.cwd = Some(PathBuf::from("/__tamma_outside_unknown__"));
    };
    let finish = |env_assignments| DirChangeResult {
        env_assignments,
        output_targets: out_targets,
        input_targets: in_targets,
    };
    if cmd == "popd" {
        pin_outside(current_ctx);
        return Some(finish(stripped_envs));
    }
    let mut j = i + 1;
    let mut after_dd = false;
    let mut positional: Vec<&str> = Vec::new();
    while j < tokens.len() {
        let tok = tokens[j].as_str();
        if !after_dd && tok == "--" {
            after_dd = true;
            j += 1;
            continue;
        }
        // Bare `-` means `$OLDPWD`, not a flag.
        if !after_dd && tok.starts_with('-') && tok.len() > 1 {
            if matches!(tok, "-L" | "-P" | "-e" | "-@" | "-n" | "-LP" | "-PL") {
                j += 1;
                continue;
            }
            pin_outside(current_ctx);
            return Some(finish(stripped_envs));
        }
        positional.push(tok);
        j += 1;
    }
    if positional.len() > 1 {
        pin_outside(current_ctx);
        return Some(finish(stripped_envs));
    }
    let target = match (cmd, positional.first().copied()) {
        ("cd", None) => "~",
        (_, Some(t)) => t,
        (_, None) => {
            pin_outside(current_ctx);
            return Some(finish(stripped_envs));
        }
    };
    if target == "-"
        || target == "~-"
        || target == "~+"
        || target.starts_with("~-/")
        || target.starts_with('+')
        || ((cdpath_non_empty || current_ctx.pwd_tainted)
            && !target.starts_with('/')
            && !target.starts_with('~'))
    {
        pin_outside(current_ctx);
        return Some(finish(stripped_envs));
    }
    let cwd = current_ctx
        .cwd
        .as_deref()
        .or(current_ctx.run_root.as_deref());
    // H1: Expand globs and braces on disk for `cd` / `pushd` targets. Only accept a glob target
    // when it expands to a single real directory inside the run/project (after symlink resolution);
    // otherwise pin cwd outside so subsequent writes/deletes escalate to 101.
    let resolved_list = resolve_logical_paths_ctx(target, cwd, current_ctx);
    if current_ctx.is_path_budget_exceeded() || resolved_list.len() != 1 {
        pin_outside(current_ctx);
        return Some(finish(stripped_envs));
    }
    let resolved = &resolved_list[0];
    if has_glob_meta(target) || target.contains('{') {
        let is_real_dir = std::fs::metadata(&resolved.raw_joined).is_ok_and(|m| m.is_dir());
        let in_run = infer_path_scope(resolved, current_ctx) == Some("run");
        if resolved.unplaceable || !is_real_dir || !in_run {
            pin_outside(current_ctx);
        } else {
            current_ctx.cwd = Some(resolved.path.clone());
        }
        return Some(finish(stripped_envs));
    }
    let escaped_via_symlink = infer_path_scope(resolved, current_ctx) == Some("outside")
        && current_ctx
            .project_root
            .as_deref()
            .or(current_ctx.run_root.as_deref())
            .is_some_and(|root| resolved.path.starts_with(normalize_path(root)));
    if resolved.unplaceable || escaped_via_symlink {
        pin_outside(current_ctx);
    } else {
        current_ctx.cwd = Some(resolved.path.clone());
    }
    Some(finish(stripped_envs))
}

/// Splits a command on `;`, `\n`, `&&`, `||` (keeping `|` and `|&` intact) while respecting quotes
/// and nested `$(...)` / backticks so whole-pipeline rules match inside compound commands and groups.
fn split_shell_pipelines(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = command.as_bytes();
    let mut i = 0;
    let mut start = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;
    let mut sub_depth: usize = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if !in_double && !in_backtick && is_comment_start(bytes, i) {
            if sub_depth == 0 {
                let piece = command[start..i].trim();
                if !piece.is_empty() {
                    out.push(piece.to_owned());
                }
                i = skip_shell_comment(bytes, i);
                start = i;
                continue;
            }
            i = skip_shell_comment(bytes, i);
            continue;
        }
        if !in_double && !in_backtick && b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            if let Some(end) = skip_ansi_c_single_quote(bytes, i) {
                i = end;
                continue;
            }
            break;
        }
        if !in_double && !in_backtick && b == b'$' && bytes.get(i + 1) == Some(&b'"') {
            in_double = true;
            i += 2;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if !in_double && b == b'\'' {
            in_single = true;
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if b == b'`' {
            in_backtick = !in_backtick;
            i += 1;
            continue;
        }
        if (b == b'$' || b == b'<' || b == b'>') && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
            sub_depth += 1;
            i += 2;
            continue;
        }
        if sub_depth > 0 {
            if b == b'(' {
                sub_depth += 1;
            } else if b == b')' {
                sub_depth -= 1;
            }
            i += 1;
            continue;
        }
        if !in_double && !in_backtick {
            let sep_len = if b == b';' || b == b'\n' {
                Some(1)
            } else if (b == b'&' && i + 1 < bytes.len() && bytes[i + 1] == b'&')
                || (b == b'|' && i + 1 < bytes.len() && bytes[i + 1] == b'|')
            {
                Some(2)
            } else if b == b'&' && is_lone_background_amp(bytes, i) {
                Some(1)
            } else {
                None
            };
            if let Some(len) = sep_len {
                let piece = command[start..i].trim();
                if !piece.is_empty() {
                    out.push(piece.to_owned());
                }
                i += len;
                start = i;
                continue;
            }
        }
        i += 1;
    }
    let tail = command[start..].trim();
    if !tail.is_empty() {
        out.push(tail.to_owned());
    }
    out
}

/// Checks rules that explicitly match pipelines/background/env-prefix forms on the full command.
fn match_whole_bash_rules(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    command: &str,
    resolver: &dyn LevelResolver,
) -> Option<Classification> {
    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    for action in &matrix.actions {
        for rule in &action.match_rules {
            let Some(inner) = rule.strip_prefix("Bash(").and_then(|s| s.strip_suffix(')')) else {
                continue;
            };
            // Only evaluate multi-segment / prefix-sensitive patterns at whole-command level.
            let is_whole_pattern = inner.contains('|')
                || inner.ends_with(" &")
                || inner.starts_with("HUSKY=0")
                || inner.contains("<(")
                || inner.contains("$(");
            if !is_whole_pattern {
                continue;
            }
            if bash_pattern_matches(inner, command)
                && evaluate_when(matrix, action, &ctx.facts, &mut unknown_facts)
            {
                let level = matrix
                    .effective_level_with(&action.id, resolver)
                    .map_or(action.level, |(l, _)| l);
                candidates.push(MatchedCandidate {
                    action,
                    rule_key: rule.as_str(),
                    has_when: !action.when.is_empty(),
                    level,
                });
            }
        }
    }
    select_winner(&candidates).map(|winner| {
        build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        )
    })
}

/// Result of peeling git global options before the subcommand.
struct PeeledGit {
    argv: Vec<String>,
    cwd_override: Option<PathBuf>,
    git_dir_outside: bool,
    explicit_dir_outside: bool,
    inline_scripts: Vec<String>,
    dangerous_config: bool,
    hook_config: bool,
}

/// Allowlist of purely cosmetic / identity / workflow git config keys that cannot run programs,
/// load external config/files, redirect hooks/worktree/gitdir/remotes, or alter transport/signing.
/// Every other key in `-c`, `--config-env`, `GIT_CONFIG_*`, or `git config <key> <val>` escalates
/// to `fs.write.git_hooks` (90) at minimum.
fn is_safe_git_config_key(key: &str) -> bool {
    let k = key.trim().to_ascii_lowercase();
    k.starts_with("user.")
        || k.starts_with("color.")
        || k.starts_with("advice.")
        || k.starts_with("log.")
        || matches!(
            k.as_str(),
            "format.pretty"
                | "core.quotepath"
                | "core.autocrlf"
                | "core.safecrlf"
                | "core.eol"
                | "core.ignorecase"
                | "core.filemode"
                | "core.abbrev"
                | "core.longpaths"
                | "core.preloadindex"
                | "core.untrackedcache"
                | "init.defaultbranch"
                | "pull.rebase"
                | "pull.ff"
                | "push.default"
                | "push.autosetupremote"
                | "push.followtags"
                | "diff.renames"
                | "diff.algorithm"
                | "diff.colormoved"
                | "diff.noprefix"
                | "diff.mnemonicprefix"
                | "diff.statgraphwidth"
                | "diff.wserrorhighlight"
                | "merge.conflictstyle"
                | "merge.ff"
                | "merge.renamelimit"
                | "merge.verbosity"
                | "rebase.autostash"
                | "rebase.autosquash"
                | "rebase.stat"
                | "status.short"
                | "status.branch"
                | "status.showuntrackedfiles"
                | "status.submodulesummary"
                | "branch.sort"
                | "branch.autosetuprebase"
                | "branch.autosetupmerge"
                | "tag.sort"
                | "fetch.prune"
                | "fetch.prunetags"
                | "checkout.defaultremote"
                | "commit.verbose"
                | "commit.status"
                | "grep.linenumber"
                | "grep.patterntype"
                | "grep.extendedregexp"
        )
}

/// Returns true if a git config override `key=val` is a known-safe disabling value
/// (e.g. `core.fsmonitor=false`, `core.pager=cat`, `commit.gpgsign=false`).
fn is_safe_git_config_key_value(key_lower: &str, val: Option<&str>) -> bool {
    let Some(v) = val else {
        return false;
    };
    let vl = v.trim().to_ascii_lowercase();
    match key_lower {
        "core.fsmonitor" => matches!(vl.as_str(), "" | "false" | "0" | "no" | "off"),
        "commit.gpgsign" | "tag.gpgsign" => matches!(vl.as_str(), "false" | "0" | "no" | "off"),
        "core.pager" => matches!(vl.as_str(), "" | "cat"),
        _ => false,
    }
}

/// Inspects a git `-c k=v` override using the safe-key allowlist: extracts `alias.*` scripts,
/// captures `core.worktree=<dir>` for outside-worktree escalation, allows known-safe disabling
/// values (`core.fsmonitor=false`), and escalates every other non-allowlisted key to `fs.write.git_hooks` (90).
fn inspect_git_config_override(
    kv: &str,
    inline_scripts: &mut Vec<String>,
    worktree_overrides: &mut Vec<String>,
    dangerous_config: &mut bool,
    hook_config: &mut bool,
) {
    let (key, val) = match kv.split_once('=') {
        Some((k, v)) => (k.trim(), Some(v)),
        None => (kv.trim(), None),
    };
    let key_lower = key.to_ascii_lowercase();
    if key_lower.starts_with("alias.") {
        *dangerous_config = true;
        *hook_config = true;
        if let Some(v) = val {
            let trimmed_v = v.trim_start();
            if let Some(shell_cmd) = trimmed_v.strip_prefix('!') {
                if !shell_cmd.trim().is_empty() {
                    inline_scripts.push(shell_cmd.to_owned());
                }
            } else if !trimmed_v.is_empty() {
                inline_scripts.push(format!("git {trimmed_v}"));
            }
        }
    } else if key_lower == "core.worktree" {
        *dangerous_config = true;
        *hook_config = true;
        if let Some(v) = val {
            if !v.trim().is_empty() {
                worktree_overrides.push(v.trim().to_owned());
            }
        }
    } else if !is_safe_git_config_key(&key_lower) && !is_safe_git_config_key_value(&key_lower, val)
    {
        *dangerous_config = true;
        *hook_config = true;
    }
}

/// Peels git global options before the subcommand (`-c k=v`, `-C dir`, `--no-pager`, `-p`, `-P`,
/// `--git-dir=...`, `--work-tree=...`, etc.), extracting any inline alias commands or dangerous
/// config overrides so `-c` can never hide code execution.
fn peel_git_global_options(argv: &[String], ctx: &MatchContext) -> PeeledGit {
    let mut out = vec!["git".to_owned()];
    let mut cwd_override: Option<PathBuf> = None;
    let mut git_dir_outside = false;
    let mut explicit_dir_outside = false;
    let mut inline_scripts = Vec::new();
    let mut worktree_overrides = Vec::new();
    let mut dangerous_config = false;
    let mut hook_config = false;
    let mut i = 1usize;

    let check_dir_outside =
        |dir: &str, base_cwd: Option<&Path>, ctx: &MatchContext| -> (PathBuf, bool) {
            let mut outside = false;
            let mut chosen = PathBuf::from("/__tamma_outside_unknown__");
            for r in resolve_logical_paths_ctx(dir, base_cwd, ctx) {
                let sc = infer_path_scope(&r, ctx);
                if r.unplaceable || matches!(sc, Some("outside") | Some("project")) {
                    outside = true;
                } else {
                    chosen = r.path;
                }
            }
            (chosen, outside)
        };

    while i < argv.len() {
        let arg = argv[i].as_str();
        if !arg.starts_with('-') {
            break;
        }
        if arg == "-c" {
            if let Some(kv) = argv.get(i + 1) {
                inspect_git_config_override(
                    kv,
                    &mut inline_scripts,
                    &mut worktree_overrides,
                    &mut dangerous_config,
                    &mut hook_config,
                );
            } else {
                dangerous_config = true;
                hook_config = true;
            }
            i += 2;
            continue;
        }
        if let Some(kv) = arg.strip_prefix("-c").filter(|r| !r.is_empty()) {
            inspect_git_config_override(
                kv,
                &mut inline_scripts,
                &mut worktree_overrides,
                &mut dangerous_config,
                &mut hook_config,
            );
            i += 1;
            continue;
        }
        if arg == "--config-env" {
            dangerous_config = true;
            hook_config = true;
            i += 2;
            continue;
        }
        if arg.starts_with("--config-env=") {
            dangerous_config = true;
            hook_config = true;
            i += 1;
            continue;
        }
        if arg.starts_with("--exec-path=") {
            dangerous_config = true;
            hook_config = true;
            i += 1;
            continue;
        }
        if arg == "--exec-path" {
            if i + 1 < argv.len() {
                // `git --exec-path <dir> <subcmd>` redirects git's helper binaries -> 90.
                dangerous_config = true;
                hook_config = true;
                i += 2;
                continue;
            }
            // Bare `git --exec-path` only prints the path; keep it in argv for read handling.
            break;
        }
        if arg == "--git-dir" {
            // H12: `--git-dir` redirects git to an agent-controlled repo/config (same as `GIT_DIR` -> 90).
            dangerous_config = true;
            if let Some(dir) = argv.get(i + 1) {
                let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
                let (_, is_out) = check_dir_outside(dir, cwd, ctx);
                if is_out {
                    git_dir_outside = true;
                    explicit_dir_outside = true;
                } else {
                    hook_config = true;
                }
            } else {
                hook_config = true;
            }
            i += 2;
            continue;
        }
        if let Some(dir) = arg.strip_prefix("--git-dir=") {
            // H12: `--git-dir=` redirects git to an agent-controlled repo/config -> 90.
            dangerous_config = true;
            let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
            let (_, is_out) = check_dir_outside(dir, cwd, ctx);
            if is_out {
                git_dir_outside = true;
                explicit_dir_outside = true;
            } else {
                hook_config = true;
            }
            i += 1;
            continue;
        }
        if matches!(arg, "--work-tree" | "--namespace" | "--super-prefix") {
            if arg == "--work-tree" {
                // H12: `--work-tree` overrides the repository working tree -> 90 (or 101 if outside + mutating).
                dangerous_config = true;
                if let Some(dir) = argv.get(i + 1) {
                    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
                    let (p, is_out) = check_dir_outside(dir, cwd, ctx);
                    cwd_override = Some(p);
                    if is_out {
                        explicit_dir_outside = true;
                    } else {
                        hook_config = true;
                    }
                } else {
                    hook_config = true;
                }
            } else if arg == "--namespace" {
                dangerous_config = true;
            }
            i += 2;
            continue;
        }
        if arg == "-C" {
            if let Some(dir) = argv.get(i + 1) {
                let cwd = cwd_override
                    .as_deref()
                    .or(ctx.cwd.as_deref())
                    .or(ctx.run_root.as_deref());
                let (p, is_out) = check_dir_outside(dir, cwd, ctx);
                cwd_override = Some(p);
                if is_out {
                    explicit_dir_outside = true;
                }
            }
            i += 2;
            continue;
        }
        if let Some(dir) = arg.strip_prefix("--work-tree=") {
            // H12: `--work-tree=` overrides the repository working tree -> 90 (or 101 if outside + mutating).
            dangerous_config = true;
            let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
            let (p, is_out) = check_dir_outside(dir, cwd, ctx);
            cwd_override = Some(p);
            if is_out {
                explicit_dir_outside = true;
            } else {
                hook_config = true;
            }
            i += 1;
            continue;
        }
        if arg.starts_with("--namespace=") || arg == "--bare" {
            dangerous_config = true;
            i += 1;
            continue;
        }
        if arg.starts_with("--super-prefix=")
            || matches!(
                arg,
                "--no-pager"
                    | "-p"
                    | "--paginate"
                    | "-P"
                    | "--no-replace-objects"
                    | "--literal-pathspecs"
                    | "--glob-pathspecs"
                    | "--noglob-pathspecs"
                    | "--icase-pathspecs"
                    | "--no-optional-locks"
                    | "--html-path"
                    | "--man-path"
                    | "--info-path"
            )
        {
            i += 1;
            continue;
        }
        // Unknown git global option: stop peeling so it isn't silently discarded.
        break;
    }
    for wt in &worktree_overrides {
        let cwd = cwd_override
            .as_deref()
            .or(ctx.cwd.as_deref())
            .or(ctx.run_root.as_deref());
        let (p, is_out) = check_dir_outside(wt, cwd, ctx);
        cwd_override = Some(p);
        if is_out {
            explicit_dir_outside = true;
        }
    }
    if i < argv.len() {
        out.extend(argv[i..].iter().cloned());
    }
    PeeledGit {
        argv: out,
        cwd_override,
        git_dir_outside,
        explicit_dir_outside,
        inline_scripts,
        dangerous_config,
        hook_config,
    }
}

/// Returns true if a peeled `git` subcommand is purely read-only (does not mutate files or refs).
fn is_git_readonly_subcommand(argv: &[String]) -> bool {
    match argv.get(1).map(String::as_str) {
        Some(
            "status" | "diff" | "log" | "show" | "rev-parse" | "describe" | "shortlog" | "blame"
            | "ls-files" | "ls-tree" | "cat-file" | "rev-list" | "merge-base" | "diff-tree"
            | "diff-files" | "diff-index" | "range-diff" | "whatchanged" | "grep",
        ) => true,
        Some("reflog") => !argv[2..]
            .iter()
            .any(|a| matches!(a.as_str(), "expire" | "delete" | "drop")),
        Some("branch") => {
            argv.len() == 2
                || argv[2..].iter().all(|a| {
                    matches!(
                        a.as_str(),
                        "--list"
                            | "-l"
                            | "-a"
                            | "--all"
                            | "-r"
                            | "--remotes"
                            | "-v"
                            | "-vv"
                            | "--verbose"
                            | "--show-current"
                    )
                })
        }
        Some("tag") => {
            argv.len() == 2
                || argv[2..]
                    .iter()
                    .any(|a| matches!(a.as_str(), "-l" | "--list"))
        }
        Some("remote") => {
            argv.len() == 2
                || argv
                    .get(2)
                    .is_some_and(|a| matches!(a.as_str(), "-v" | "--verbose" | "show"))
        }
        _ => false,
    }
}

/// Extracts commands embedded inside `git` subcommands (`rebase -x/--exec`, `bisect run`,
/// `submodule foreach`, `filter-branch --*-filter`, `difftool -x/--extcmd`, `grep -O`,
/// `clone/fetch/pull --upload-pack/-u`, `push --receive-pack/--exec`).
fn extract_git_embedded_commands(argv: &[String]) -> Vec<String> {
    let mut cmds = Vec::new();
    let Some(sub) = argv.get(1).map(String::as_str) else {
        return cmds;
    };
    match sub {
        "rebase" => {
            let mut i = 2usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if matches!(a, "-x" | "--exec") {
                    if let Some(c) = argv.get(i + 1) {
                        cmds.push(c.clone());
                    }
                    i += 2;
                    continue;
                }
                if let Some(c) = a
                    .strip_prefix("--exec=")
                    .or_else(|| a.strip_prefix("-x").filter(|r| !r.is_empty()))
                {
                    cmds.push(c.to_owned());
                }
                i += 1;
            }
        }
        "bisect" if argv.get(2).map(String::as_str) == Some("run") && argv.len() > 3 => {
            cmds.push(shell_quote_argv(&argv[3..]));
        }
        "submodule" if argv.get(2).map(String::as_str) == Some("foreach") => {
            let mut i = 3usize;
            while i < argv.len() && argv[i].starts_with('-') {
                let a = argv[i].as_str();
                i += 1;
                if a == "--" {
                    break;
                }
            }
            if i < argv.len() {
                cmds.push(argv[i..].join(" "));
            }
        }
        "filter-branch" => {
            let mut i = 2usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if matches!(
                    a,
                    "--env-filter"
                        | "--tree-filter"
                        | "--index-filter"
                        | "--parent-filter"
                        | "--msg-filter"
                        | "--commit-filter"
                        | "--tag-name-filter"
                ) {
                    if let Some(c) = argv.get(i + 1) {
                        cmds.push(c.clone());
                    }
                    i += 2;
                    continue;
                }
                for prefix in [
                    "--env-filter=",
                    "--tree-filter=",
                    "--index-filter=",
                    "--parent-filter=",
                    "--msg-filter=",
                    "--commit-filter=",
                    "--tag-name-filter=",
                ] {
                    if let Some(c) = a.strip_prefix(prefix) {
                        if !c.is_empty() {
                            cmds.push(c.to_owned());
                        }
                    }
                }
                i += 1;
            }
        }
        "difftool" => {
            let mut i = 2usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if matches!(a, "-x" | "--extcmd") {
                    if let Some(c) = argv.get(i + 1) {
                        cmds.push(c.clone());
                    }
                    i += 2;
                    continue;
                }
                if let Some(c) = a
                    .strip_prefix("--extcmd=")
                    .or_else(|| a.strip_prefix("-x").filter(|r| !r.is_empty()))
                {
                    cmds.push(c.to_owned());
                }
                i += 1;
            }
        }
        "grep" => {
            let mut i = 2usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if a == "--" {
                    break;
                }
                if matches!(a, "-O" | "--open-files-in-pager") {
                    if let Some(c) = argv.get(i + 1) {
                        cmds.push(c.clone());
                    }
                    i += 2;
                    continue;
                }
                if let Some(c) = a
                    .strip_prefix("--open-files-in-pager=")
                    .or_else(|| a.strip_prefix("-O").filter(|r| !r.is_empty()))
                {
                    cmds.push(c.to_owned());
                }
                i += 1;
            }
        }
        _ => {}
    }
    // Universal git transport/remote exec flags across ALL subcommands (`clone`, `fetch`, `pull`,
    // `ls-remote`, `archive --remote`, `push`, `send-pack`, `fetch-pack`, `remote`, etc.):
    // exact OR git-abbreviated `--upload-pack` / `--receive-pack` / `--exec`, plus `-u` on upload-pack subcommands.
    let sub_has_short_u_upload_pack =
        matches!(sub, "clone" | "fetch" | "pull" | "ls-remote" | "fetch-pack");
    let is_exec_long_flag = |name: &str| -> bool {
        if name.is_empty() {
            return false;
        }
        let is_up = "upload-pack".starts_with(name)
            && (name.len() >= 2 || (sub_has_short_u_upload_pack && name == "u"));
        let is_rp = "receive-pack".starts_with(name) && name.len() >= 4;
        let is_ex = matches!(sub, "push" | "archive" | "rebase")
            && "exec".starts_with(name)
            && name.len() >= 2;
        is_up || is_rp || is_ex
    };
    let mut i = 2usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            break;
        }
        if let Some(rest) = a.strip_prefix("--") {
            if let Some((opt_name, val)) = rest.split_once('=') {
                if is_exec_long_flag(opt_name)
                    && !val.is_empty()
                    && !cmds.iter().any(|existing| existing == val)
                {
                    cmds.push(val.to_owned());
                }
                i += 1;
                continue;
            }
            if is_exec_long_flag(rest) {
                if let Some(c) = argv.get(i + 1) {
                    if !c.is_empty() && !cmds.contains(c) {
                        cmds.push(c.clone());
                    }
                }
                i += 2;
                continue;
            }
        }
        if sub_has_short_u_upload_pack && a == "-u" {
            if let Some(c) = argv.get(i + 1) {
                if !c.is_empty() && !cmds.contains(c) {
                    cmds.push(c.clone());
                }
            }
            i += 2;
            continue;
        }
        if sub_has_short_u_upload_pack {
            if let Some(c) = a.strip_prefix("-u").filter(|r| !r.is_empty()) {
                if !cmds.iter().any(|existing| existing == c) {
                    cmds.push(c.to_owned());
                }
            }
        }
        i += 1;
    }
    cmds
}

/// Structural rule A2: a command word containing `/` or `\` gets the command's low level ONLY
/// when its parent directory is a trusted system bin directory (with no `..` traversal).
/// Untrusted paths (`./ls`, `src/ls`, `/tmp/ls`, `bin/rg`, `./git`) floor at `shell.run` (85).
fn is_trusted_command_path(raw_cmd: &str) -> bool {
    if !raw_cmd.contains('/') && !raw_cmd.contains('\\') {
        return true;
    }
    let p = Path::new(raw_cmd);
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    matches!(
        p.parent().and_then(Path::to_str),
        Some("/bin" | "/usr/bin" | "/usr/local/bin" | "/opt/homebrew/bin")
    )
}

/// Structural rule B4: `printf -v NAME ...` / `printf -vNAME ...` assigns a shell variable and
/// must be evaluated with the same rules as `NAME=...` env prefixes (`printf -v PATH ...` -> >= 85).
fn extract_printf_var_assignments(argv: &[String]) -> Vec<(String, String)> {
    let is_printf = argv
        .first()
        .is_some_and(|s| s.rsplit(['/', '\\']).next().unwrap_or(s) == "printf");
    if !is_printf {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            break;
        }
        if a == "-v" {
            if let Some(var) = argv.get(i + 1) {
                let val = if i + 2 < argv.len() {
                    argv[i + 2..].join(" ")
                } else {
                    String::new()
                };
                out.push((var.clone(), val));
            } else {
                out.push(("_PRINTF_V".to_owned(), String::new()));
            }
            i += 2;
            continue;
        }
        if let Some(var) = a.strip_prefix("-v").filter(|r| !r.is_empty()) {
            let val = if i + 1 < argv.len() {
                argv[i + 1..].join(" ")
            } else {
                String::new()
            };
            out.push((var.to_owned(), val));
            i += 1;
            continue;
        }
        i += 1;
    }
    out
}

/// Option allowlist specification for a command/subcommand that can classify below 85 (A3).
/// Long options MUST match exact names (never abbreviations). Any option outside the allowlist
/// floors the segment at `shell.run` (85).
struct OptionSpec {
    short_bool: &'static str,
    short_val: &'static str,
    long_bool: &'static [&'static str],
    long_val: &'static [&'static str],
    long_opt_val: &'static [&'static str],
    allow_numeric_short: bool,
    allow_double_dash_paths: bool,
}

impl OptionSpec {
    const fn new(
        short_bool: &'static str,
        short_val: &'static str,
        long_bool: &'static [&'static str],
        long_val: &'static [&'static str],
        long_opt_val: &'static [&'static str],
        allow_numeric_short: bool,
    ) -> Self {
        Self {
            short_bool,
            short_val,
            long_bool,
            long_val,
            long_opt_val,
            allow_numeric_short,
            allow_double_dash_paths: false,
        }
    }

    const fn with_double_dash_paths(mut self) -> Self {
        self.allow_double_dash_paths = true;
        self
    }
}

fn check_options_against_spec(args: &[String], spec: &OptionSpec, allow_chmod_mode: bool) -> bool {
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            // Structural rule B2: `--` passthrough floors at 85 unless this spec explicitly
            // guarantees operands after `--` are plain paths checked as paths.
            return spec.allow_double_dash_paths;
        }
        if a == "-" || !a.starts_with('-') {
            i += 1;
            continue;
        }
        if allow_chmod_mode && is_chmod_symbolic_mode_flag(a) {
            i += 1;
            continue;
        }
        if a.starts_with("--") {
            if let Some((name, _val)) = a.split_once('=') {
                if spec.long_val.contains(&name) || spec.long_opt_val.contains(&name) {
                    i += 1;
                    continue;
                }
                return false;
            }
            if spec.long_bool.contains(&a) || spec.long_opt_val.contains(&a) {
                i += 1;
                continue;
            }
            if spec.long_val.contains(&a) {
                i += 2;
                continue;
            }
            return false;
        }
        // Short flag or short-flag cluster (`-lahtr`, `-n20`, `-mmsg`, `-10`).
        let body = &a[1..];
        if spec.allow_numeric_short && body.bytes().all(|b| b.is_ascii_digit()) {
            i += 1;
            continue;
        }
        let mut chars = body.chars().peekable();
        let mut consumed_next = false;
        while let Some(ch) = chars.next() {
            if spec.short_val.contains(ch) {
                // Rest of token is the attached value (if any), else next argv token is the value.
                if chars.peek().is_none() {
                    consumed_next = true;
                }
                break;
            }
            if spec.short_bool.contains(ch) {
                continue;
            }
            return false;
        }
        i += if consumed_next { 2 } else { 1 };
    }
    true
}

fn is_chmod_symbolic_mode_flag(tok: &str) -> bool {
    let Some(rest) = tok.strip_prefix('-') else {
        return false;
    };
    !rest.is_empty()
        && rest
            .chars()
            .all(|c| matches!(c, 'r' | 'w' | 'x' | 'X' | 's' | 't'))
}

fn find_options_allowlisted(args: &[String]) -> bool {
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if !a.starts_with('-') || a == "-" {
            i += 1;
            continue;
        }
        // Value-taking read/filter predicates:
        if matches!(
            a,
            "-name"
                | "-iname"
                | "-path"
                | "-ipath"
                | "-wholename"
                | "-iwholename"
                | "-regex"
                | "-iregex"
                | "-type"
                | "-xtype"
                | "-maxdepth"
                | "-mindepth"
                | "-mtime"
                | "-mmin"
                | "-atime"
                | "-amin"
                | "-ctime"
                | "-cmin"
                | "-size"
                | "-perm"
                | "-user"
                | "-group"
                | "-newer"
                | "-anewer"
                | "-cnewer"
                | "-regextype"
                | "-printf"
                | "-links"
                | "-inum"
                | "-samefile"
        ) {
            i += 2;
            continue;
        }
        // Zero-arg read/filter/delete predicates (`-delete` is classified by the delete path):
        if matches!(
            a,
            "-empty"
                | "-not"
                | "-and"
                | "-or"
                | "-a"
                | "-o"
                | "-print"
                | "-print0"
                | "-ls"
                | "-prune"
                | "-depth"
                | "-xdev"
                | "-mount"
                | "-follow"
                | "-L"
                | "-H"
                | "-P"
                | "-E"
                | "-d"
                | "-delete"
                | "-readable"
                | "-writable"
                | "-executable"
                | "-true"
                | "-false"
                | "-daystart"
                | "-ignore_readdir_race"
                | "-noignore_readdir_race"
                | "-noleaf"
                | "-warn"
                | "-nowarn"
        ) {
            i += 1;
            continue;
        }
        return false;
    }
    true
}

fn go_test_options_allowlisted(args: &[String]) -> bool {
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            return false;
        }
        if !a.starts_with('-') || a == "-" {
            i += 1;
            continue;
        }
        let name = a.split_once('=').map_or(a, |(n, _)| n);
        if matches!(
            name,
            "-v" | "-race"
                | "-short"
                | "-failfast"
                | "-json"
                | "-cover"
                | "-benchmem"
                | "-fullpath"
                | "-x"
                | "-n"
                | "-a"
                | "-work"
        ) {
            i += 1;
            continue;
        }
        if matches!(
            name,
            "-run"
                | "-skip"
                | "-bench"
                | "-count"
                | "-timeout"
                | "-parallel"
                | "-tags"
                | "-coverprofile"
                | "-covermode"
                | "-coverpkg"
                | "-cpu"
                | "-benchtime"
                | "-list"
                | "-fuzz"
                | "-fuzztime"
                | "-shuffle"
        ) {
            i += if a.contains('=') { 1 } else { 2 };
            continue;
        }
        return false;
    }
    true
}

/// Structural rule A3: verifies every option on commands/subcommands that can classify below 85
/// against an explicit per-command allowlist (exact long-option names only — abbreviations fail).
/// Returns `true` when all options are allowlisted (or the command has no allowlist because it
/// does not have a low-level rule), and `false` when an unknown/unlisted option must floor at 85.
fn command_options_allowlisted(cmd0: &str, argv: &[String]) -> bool {
    if argv.len() <= 1 {
        return true;
    }
    let args = &argv[1..];
    match cmd0 {
        "ls" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "1aAbBcCdDfFgGhHiIkKlLmMnNoOpPqQrRsStTuUvWxX@",
                "wIT",
                &[
                    "--all",
                    "--almost-all",
                    "--author",
                    "--directory",
                    "--dired",
                    "--classify",
                    "--full-time",
                    "--group-directories-first",
                    "--human-readable",
                    "--si",
                    "--inode",
                    "--kibibytes",
                    "--literal",
                    "--numeric-uid-gid",
                    "--no-group",
                    "--hide-control-chars",
                    "--quote-name",
                    "--reverse",
                    "--recursive",
                    "--size",
                    "--zero",
                    "--help",
                    "--version",
                ],
                &[
                    "--block-size",
                    "--format",
                    "--hide",
                    "--ignore",
                    "--indicator-style",
                    "--quoting-style",
                    "--sort",
                    "--time",
                    "--time-style",
                    "--tabsize",
                    "--width",
                ],
                &["--color", "--hyperlink", "--classify", "--time-style"],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "cat" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "AbeEnstTuv",
                "",
                &[
                    "--show-all",
                    "--number-nonblank",
                    "--show-ends",
                    "--number",
                    "--squeeze-blank",
                    "--show-tabs",
                    "--show-nonprinting",
                    "--help",
                    "--version",
                ],
                &[],
                &[],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "head" | "tail" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "qvzfF",
                "nc",
                &[
                    "--quiet",
                    "--silent",
                    "--verbose",
                    "--zero-terminated",
                    "--follow",
                    "--retry",
                    "--help",
                    "--version",
                ],
                &[
                    "--lines",
                    "--bytes",
                    "--pid",
                    "--sleep-interval",
                    "--max-unchanged-stats",
                ],
                &["--follow"],
                true,
            )
            .with_double_dash_paths(),
            false,
        ),
        "wc" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "clmLw",
                "",
                &[
                    "--bytes",
                    "--chars",
                    "--lines",
                    "--max-line-length",
                    "--words",
                    "--help",
                    "--version",
                ],
                &["--total"],
                &[],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "rg" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "aFHhiILlncoPqrsSuvwxz.",
                "ABCdefgjmMrtT",
                &[
                    "--auto-hybrid-regex",
                    "--binary",
                    "--block-buffered",
                    "--byte-offset",
                    "--case-sensitive",
                    "--column",
                    "--count",
                    "--count-matches",
                    "--crlf",
                    "--files",
                    "--files-with-matches",
                    "--files-without-match",
                    "--fixed-strings",
                    "--follow",
                    "--glob-case-insensitive",
                    "--heading",
                    "--hidden",
                    "--ignore-case",
                    "--include-zero",
                    "--invert-match",
                    "--json",
                    "--line-buffered",
                    "--line-number",
                    "--line-regexp",
                    "--multiline",
                    "--multiline-dotall",
                    "--no-config",
                    "--no-filename",
                    "--no-heading",
                    "--no-ignore",
                    "--no-ignore-dot",
                    "--no-ignore-exclude",
                    "--no-ignore-files",
                    "--no-ignore-global",
                    "--no-ignore-messages",
                    "--no-ignore-parent",
                    "--no-ignore-vcs",
                    "--no-line-number",
                    "--no-messages",
                    "--no-mmap",
                    "--no-multiline",
                    "--no-pcre2-unicode",
                    "--no-require-git",
                    "--no-text",
                    "--no-unicode",
                    "--null",
                    "--null-data",
                    "--one-file-system",
                    "--only-matching",
                    "--passthru",
                    "--pcre2",
                    "--pretty",
                    "--quiet",
                    "--search-zip",
                    "--smart-case",
                    "--sort-files",
                    "--stats",
                    "--text",
                    "--trim",
                    "--type-list",
                    "--unrestricted",
                    "--vimgrep",
                    "--with-filename",
                    "--word-regexp",
                    "--help",
                    "--version",
                ],
                &[
                    "--after-context",
                    "--before-context",
                    "--color",
                    "--colors",
                    "--context",
                    "--context-separator",
                    "--encoding",
                    "--engine",
                    "--field-context-separator",
                    "--field-match-separator",
                    "--file",
                    "--glob",
                    "--iglob",
                    "--ignore-file",
                    "--max-columns",
                    "--max-count",
                    "--max-depth",
                    "--max-filesize",
                    "--path-separator",
                    "--pre-glob",
                    "--regexp",
                    "--replace",
                    "--sort",
                    "--sortr",
                    "--threads",
                    "--type",
                    "--type-add",
                    "--type-clear",
                    "--type-not",
                ],
                &["--color"],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "grep" | "egrep" | "fgrep" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "aabcEFGHhIilLnoPqRrsTuvVwxyZz",
                "ABCdefm",
                &[
                    "--extended-regexp",
                    "--fixed-strings",
                    "--basic-regexp",
                    "--perl-regexp",
                    "--ignore-case",
                    "--no-ignore-case",
                    "--word-regexp",
                    "--line-regexp",
                    "--null-data",
                    "--no-messages",
                    "--invert-match",
                    "--count",
                    "--files-without-match",
                    "--files-with-matches",
                    "--only-matching",
                    "--quiet",
                    "--silent",
                    "--text",
                    "--with-filename",
                    "--no-filename",
                    "--line-number",
                    "--initial-tab",
                    "--byte-offset",
                    "--null",
                    "--recursive",
                    "--dereference-recursive",
                    "--line-buffered",
                    "--binary",
                    "--help",
                    "--version",
                ],
                &[
                    "--regexp",
                    "--file",
                    "--max-count",
                    "--after-context",
                    "--before-context",
                    "--context",
                    "--binary-files",
                    "--devices",
                    "--directories",
                    "--exclude",
                    "--exclude-from",
                    "--exclude-dir",
                    "--include",
                    "--label",
                    "--color",
                    "--colour",
                ],
                &["--color", "--colour"],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "find" => find_options_allowlisted(args),
        "echo" => true,
        "printf" => {
            check_options_against_spec(args, &OptionSpec::new("", "", &[], &[], &[], false), false)
        }
        "true" | "false" | ":" => true,
        "sed" => {
            // `-i`/`-i<suf>`/`-ni`/`--in-place[=suf]` are allowed for in-place write classification
            // (which routes targets through `classify_edit`); `-f`/`--file` is NOT allowlisted.
            let mut i = 0usize;
            while i < args.len() {
                let a = args[i].as_str();
                if a == "--" {
                    return true;
                }
                if !a.starts_with('-') || a == "-" {
                    i += 1;
                    continue;
                }
                if a.starts_with("--") {
                    if a == "--in-place" {
                        i += 1;
                        continue;
                    }
                    if let Some(suf) = a.strip_prefix("--in-place=") {
                        if suf.contains('/') || suf.contains('*') {
                            return false;
                        }
                        i += 1;
                        continue;
                    }
                    if a == "--expression" {
                        i += 2;
                        continue;
                    }
                    if a.starts_with("--expression=") {
                        i += 1;
                        continue;
                    }
                    if matches!(
                        a,
                        "--quiet"
                            | "--silent"
                            | "--regexp-extended"
                            | "--posix"
                            | "--separate"
                            | "--unbuffered"
                            | "--null-data"
                            | "--sandbox"
                            | "--help"
                            | "--version"
                    ) {
                        i += 1;
                        continue;
                    }
                    return false;
                }
                // Short cluster: allow `n`, `r`, `E`, `u`, `s`, `z`, `g`, `e` (val), `i` (opt-val/BSD `''`).
                let body = &a[1..];
                let mut chars = body.chars().peekable();
                let mut skip_next = false;
                while let Some(ch) = chars.next() {
                    if ch == 'e' {
                        if chars.peek().is_none() {
                            skip_next = true;
                        }
                        break;
                    }
                    if ch == 'i' {
                        // Attached backup suffix `-i.bak` consumes the rest of the token;
                        // reject any suffix containing `/` or `*` (C2 -> 101).
                        let rest_suf: String = chars.collect();
                        if rest_suf.contains('/') || rest_suf.contains('*') {
                            return false;
                        }
                        // Standalone `-i ''` skips empty BSD suffix.
                        if rest_suf.is_empty()
                            && args.get(i + 1).is_some_and(|next| next.is_empty())
                        {
                            skip_next = true;
                        }
                        break;
                    }
                    if !matches!(ch, 'n' | 'r' | 'E' | 'u' | 's' | 'z' | 'g') {
                        return false;
                    }
                }
                i += if skip_next { 2 } else { 1 };
            }
            true
        }
        "mkdir" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "pv",
                "mZ",
                &["--parents", "--verbose", "--help", "--version"],
                &["--mode", "--context"],
                &[],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "touch" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "acm",
                "drt",
                &["--no-create", "--no-dereference", "--help", "--version"],
                &["--date", "--reference", "--time"],
                &[],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "cp" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "aAbdfHiLlPnprRsvx",
                "St",
                &[
                    "--archive",
                    "--force",
                    "--interactive",
                    "--link",
                    "--dereference",
                    "--no-clobber",
                    "--no-dereference",
                    "--preserve",
                    "--parents",
                    "--recursive",
                    "--remove-destination",
                    "--symbolic-link",
                    "--update",
                    "--verbose",
                    "--one-file-system",
                    "--no-target-directory",
                    "--strip-trailing-slashes",
                    "--help",
                    "--version",
                ],
                &[
                    "--backup",
                    "--copy-contents",
                    "--preserve",
                    "--reflink",
                    "--sparse",
                    "--suffix",
                    "--target-directory",
                ],
                &["--backup", "--preserve", "--reflink", "--sparse"],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "mv" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "bfinuv",
                "St",
                &[
                    "--backup",
                    "--force",
                    "--interactive",
                    "--no-clobber",
                    "--strip-trailing-slashes",
                    "--no-target-directory",
                    "--update",
                    "--verbose",
                    "--help",
                    "--version",
                ],
                &["--backup", "--suffix", "--target-directory"],
                &["--backup"],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "ln" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "bdfFiLnPrsTv",
                "St",
                &[
                    "--backup",
                    "--directory",
                    "--force",
                    "--interactive",
                    "--logical",
                    "--no-dereference",
                    "--physical",
                    "--relative",
                    "--symbolic",
                    "--no-target-directory",
                    "--verbose",
                    "--help",
                    "--version",
                ],
                &["--backup", "--suffix", "--target-directory"],
                &["--backup"],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "rm" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "dfiIrRvpP",
                "",
                &[
                    "--force",
                    "--interactive",
                    "--one-file-system",
                    "--no-preserve-root",
                    "--preserve-root",
                    "--recursive",
                    "--dir",
                    "--verbose",
                    "--help",
                    "--version",
                ],
                &[],
                &["--interactive", "--preserve-root"],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "rmdir" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "pv",
                "",
                &["--ignore-fail-on-non-empty", "--parents", "--verbose"],
                &[],
                &[],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "unlink" => check_options_against_spec(
            args,
            &OptionSpec::new("", "", &[], &[], &[], false).with_double_dash_paths(),
            false,
        ),
        "tee" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "ai",
                "",
                &["--append", "--ignore-interrupts", "--help", "--version"],
                &[],
                &[],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "chmod" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "cfvRHLP",
                "",
                &[
                    "--changes",
                    "--silent",
                    "--quiet",
                    "--verbose",
                    "--no-preserve-root",
                    "--preserve-root",
                    "--recursive",
                    "--help",
                    "--version",
                ],
                &["--reference"],
                &[],
                false,
            )
            .with_double_dash_paths(),
            true,
        ),
        "chown" | "chgrp" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "cfhvRHLP",
                "",
                &[
                    "--changes",
                    "--dereference",
                    "--no-dereference",
                    "--silent",
                    "--quiet",
                    "--verbose",
                    "--no-preserve-root",
                    "--preserve-root",
                    "--recursive",
                    "--help",
                    "--version",
                ],
                &["--from", "--reference"],
                &[],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "tar" | "bsdtar" | "gtar" if is_tar_create(cmd0, argv) || is_tar_list(cmd0, argv) => {
            // Validate bundled old-style flags in `args[0]` (`czf`, `tzf`, `chzf`) + all `-`/`--` flags.
            let mut start_idx = 0usize;
            if let Some(first) = args.first() {
                if !first.starts_with('-') && first.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    if !first.chars().all(|c| "ctvzjJphLPkOmwUfC".contains(c)) {
                        return false;
                    }
                    start_idx = if first.contains('f') { 2 } else { 1 };
                }
            }
            if start_idx >= args.len() {
                return true;
            }
            check_options_against_spec(
                &args[start_idx..],
                &OptionSpec::new(
                    "ctvzjJphLPkOmwU",
                    "fC",
                    &[
                        "--create",
                        "--list",
                        "--verbose",
                        "--gzip",
                        "--gunzip",
                        "--bzip2",
                        "--xz",
                        "--zstd",
                        "--dereference",
                        "--preserve-permissions",
                        "--same-permissions",
                        "--numeric-owner",
                        "--no-same-owner",
                        "--one-file-system",
                        "--exclude-vcs",
                        "--exclude-caches",
                        "--help",
                        "--version",
                    ],
                    &[
                        "--file",
                        "--directory",
                        "--exclude",
                        "--exclude-from",
                        "--transform",
                        "--strip-components",
                    ],
                    &[],
                    false,
                ),
                false,
            )
        }
        "zip" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "rquvjy0123456789DFgklmoS",
                "xb",
                &[
                    "--recurse-paths",
                    "--quiet",
                    "--update",
                    "--verbose",
                    "--junk-paths",
                    "--symlinks",
                    "--filesync",
                    "--grow",
                    "--move",
                    "--help",
                    "--version",
                ],
                &["--exclude", "--include"],
                &[],
                false,
            ),
            false,
        ),
        "curl" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "sSLiIvfkG46",
                "oXHm",
                &[
                    "--silent",
                    "--show-error",
                    "--location",
                    "--include",
                    "--head",
                    "--verbose",
                    "--fail",
                    "--fail-with-body",
                    "--insecure",
                    "--get",
                    "--compressed",
                    "--ipv4",
                    "--ipv6",
                    "--help",
                ],
                &[
                    "--output",
                    "--request",
                    "--header",
                    "--max-time",
                    "--connect-timeout",
                    "--retry",
                    "--user-agent",
                    "--referer",
                    "--range",
                ],
                &[],
                false,
            ),
            false,
        ),
        "wget" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "qnvSc46",
                "OPTt",
                &[
                    "--quiet",
                    "--no-verbose",
                    "--verbose",
                    "--spider",
                    "--continue",
                    "--timestamping",
                    "--no-clobber",
                    "--content-disposition",
                    "--inet4-only",
                    "--inet6-only",
                    "--help",
                ],
                &[
                    "--output-document",
                    "--directory-prefix",
                    "--tries",
                    "--timeout",
                    "--header",
                    "--user-agent",
                ],
                &[],
                false,
            ),
            false,
        ),
        "cargo" => match argv.get(1).map(String::as_str) {
            Some("test" | "check" | "clippy" | "fmt" | "build" | "bench" | "doc") => {
                check_options_against_spec(
                    &argv[2..],
                    &OptionSpec::new(
                        "qvr",
                        "pFj",
                        &[
                            "--workspace",
                            "--all",
                            "--all-targets",
                            "--all-features",
                            "--no-default-features",
                            "--lib",
                            "--bins",
                            "--tests",
                            "--benches",
                            "--examples",
                            "--doc",
                            "--release",
                            "--locked",
                            "--frozen",
                            "--offline",
                            "--quiet",
                            "--verbose",
                            "--no-run",
                            "--no-fail-fast",
                            "--nocapture",
                            "--ignored",
                            "--include-ignored",
                            "--exact",
                            "--list",
                            "--show-output",
                            "--check",
                            "--fix",
                            "--allow-dirty",
                            "--allow-staged",
                            "--help",
                        ],
                        &[
                            "--package",
                            "--bin",
                            "--test",
                            "--bench",
                            "--example",
                            "--features",
                            "--jobs",
                            "--target",
                            "--profile",
                            "--manifest-path",
                            "--color",
                            "--message-format",
                            "--test-threads",
                            "--format",
                            "--skip",
                        ],
                        &["--color"],
                        false,
                    ),
                    false,
                )
            }
            Some("fetch") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "qv",
                    "",
                    &[
                        "--locked",
                        "--frozen",
                        "--offline",
                        "--quiet",
                        "--verbose",
                        "--help",
                    ],
                    &["--manifest-path", "--target", "--color"],
                    &["--color"],
                    false,
                ),
                false,
            ),
            Some("add") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "qv",
                    "pF",
                    &[
                        "--dev",
                        "--build",
                        "--optional",
                        "--no-default-features",
                        "--default-features",
                        "--offline",
                        "--locked",
                        "--frozen",
                        "--quiet",
                        "--verbose",
                        "--dry-run",
                        "--help",
                    ],
                    &[
                        "--package",
                        "--features",
                        "--rename",
                        "--manifest-path",
                        "--color",
                    ],
                    &["--color"],
                    false,
                ),
                false,
            ),
            _ => false,
        },
        "npm" => match argv.get(1).map(String::as_str) {
            Some("test" | "run") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "qs",
                    "w",
                    &[
                        "--silent",
                        "--quiet",
                        "--verbose",
                        "--watch",
                        "--run",
                        "--coverage",
                        "--bail",
                        "--ci",
                        "--no-cache",
                        "--updateSnapshot",
                        "--if-present",
                        "--workspaces",
                        "--help",
                    ],
                    &[
                        "--workspace",
                        "--reporter",
                        "--testPathPattern",
                        "--testNamePattern",
                        "--maxWorkers",
                    ],
                    &[],
                    false,
                ),
                false,
            ),
            Some("ci") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "qs",
                    "w",
                    &[
                        "--ignore-scripts",
                        "--prefer-offline",
                        "--offline",
                        "--no-audit",
                        "--no-fund",
                        "--silent",
                        "--quiet",
                        "--workspaces",
                        "--help",
                    ],
                    &["--workspace", "--loglevel", "--omit", "--include"],
                    &[],
                    false,
                ),
                false,
            ),
            Some("install" | "i") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "DESOqs",
                    "w",
                    &[
                        "--save",
                        "--save-dev",
                        "--save-exact",
                        "--save-optional",
                        "--save-peer",
                        "--no-save",
                        "--ignore-scripts",
                        "--prefer-offline",
                        "--offline",
                        "--no-audit",
                        "--no-fund",
                        "--silent",
                        "--quiet",
                        "--workspaces",
                        "--package-lock-only",
                        "--help",
                    ],
                    &["--workspace", "--loglevel"],
                    &[],
                    false,
                ),
                false,
            ),
            _ => false,
        },
        "pnpm" => match argv.get(1).map(String::as_str) {
            Some("test" | "run") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "qs",
                    "",
                    &[
                        "--silent",
                        "--quiet",
                        "--verbose",
                        "--watch",
                        "--run",
                        "--coverage",
                        "--bail",
                        "--ci",
                        "--no-cache",
                        "--if-present",
                        "--recursive",
                        "--help",
                    ],
                    &[
                        "--filter",
                        "--reporter",
                        "--testPathPattern",
                        "--maxWorkers",
                    ],
                    &[],
                    false,
                ),
                false,
            ),
            Some("install" | "i") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "qs",
                    "",
                    &[
                        "--frozen-lockfile",
                        "--offline",
                        "--prefer-offline",
                        "--ignore-scripts",
                        "--silent",
                        "--quiet",
                        "--prod",
                        "--dev",
                        "--help",
                    ],
                    &["--filter", "--reporter", "--loglevel"],
                    &[],
                    false,
                ),
                false,
            ),
            Some("add") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "DEOPwqs",
                    "",
                    &[
                        "--save-dev",
                        "--save-exact",
                        "--save-optional",
                        "--save-prod",
                        "--save-peer",
                        "--workspace-root",
                        "--ignore-scripts",
                        "--offline",
                        "--prefer-offline",
                        "--silent",
                        "--quiet",
                        "--help",
                    ],
                    &["--filter", "--reporter"],
                    &[],
                    false,
                ),
                false,
            ),
            _ => false,
        },
        "yarn" => match argv.get(1).map(String::as_str) {
            Some("test" | "run") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "qs",
                    "",
                    &[
                        "--silent",
                        "--quiet",
                        "--verbose",
                        "--watch",
                        "--run",
                        "--coverage",
                        "--bail",
                        "--ci",
                        "--help",
                    ],
                    &["--reporter", "--testPathPattern", "--maxWorkers"],
                    &[],
                    false,
                ),
                false,
            ),
            Some("install") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "qs",
                    "",
                    &[
                        "--immutable",
                        "--frozen-lockfile",
                        "--offline",
                        "--ignore-scripts",
                        "--silent",
                        "--quiet",
                        "--help",
                    ],
                    &[],
                    &[],
                    false,
                ),
                false,
            ),
            Some("add") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "DEOPWqs",
                    "",
                    &[
                        "--dev",
                        "--exact",
                        "--optional",
                        "--peer",
                        "--tilde",
                        "--ignore-scripts",
                        "--offline",
                        "--silent",
                        "--quiet",
                        "--help",
                    ],
                    &[],
                    &[],
                    false,
                ),
                false,
            ),
            _ => false,
        },
        "pip" | "pip3" => match argv.get(1).map(String::as_str) {
            Some("install") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "qvU",
                    "r",
                    &[
                        "--no-deps",
                        "--no-cache-dir",
                        "--quiet",
                        "--verbose",
                        "--upgrade",
                        "--dry-run",
                        "--prefer-binary",
                        "--no-build-isolation",
                        "--help",
                    ],
                    &["--requirement", "--constraint", "--only-binary"],
                    &[],
                    false,
                ),
                false,
            ),
            _ => false,
        },
        "bundle" => match argv.get(1).map(String::as_str) {
            Some("install") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "qV",
                    "j",
                    &[
                        "--quiet",
                        "--verbose",
                        "--local",
                        "--deployment",
                        "--frozen",
                        "--no-cache",
                        "--help",
                    ],
                    &["--jobs", "--retry", "--without"],
                    &[],
                    false,
                ),
                false,
            ),
            _ => false,
        },
        "dotnet" => match argv.get(1).map(String::as_str) {
            Some("restore") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "",
                    "vr",
                    &[
                        "--locked-mode",
                        "--no-cache",
                        "--force",
                        "--no-dependencies",
                        "--help",
                    ],
                    &["--verbosity", "--runtime"],
                    &[],
                    false,
                ),
                false,
            ),
            Some("add") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "",
                    "vf",
                    &["--prerelease", "--no-restore", "--help"],
                    &["--version", "--framework"],
                    &[],
                    false,
                ),
                false,
            ),
            Some("ef") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "v",
                    "pcs",
                    &["--verbose", "--no-build", "--help"],
                    &["--project", "--startup-project", "--context"],
                    &[],
                    false,
                ),
                false,
            ),
            _ => false,
        },
        "pytest" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "vqxs",
                "km",
                &[
                    "--verbose",
                    "--quiet",
                    "--exitfirst",
                    "--collect-only",
                    "--lf",
                    "--last-failed",
                    "--ff",
                    "--failed-first",
                    "--no-header",
                    "--help",
                ],
                &[
                    "--maxfail",
                    "--tb",
                    "--capture",
                    "--durations",
                    "--rootdir",
                    "--ignore",
                ],
                &[],
                false,
            ),
            false,
        ),
        "go" => match argv.get(1).map(String::as_str) {
            Some("test") => go_test_options_allowlisted(&argv[2..]),
            Some("mod") if argv.get(2).map(String::as_str) == Some("download") => {
                check_options_against_spec(
                    &argv[3..],
                    &OptionSpec::new("x", "", &["-json", "--json"], &[], &[], false),
                    false,
                )
            }
            Some("get") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new("utvd", "", &[], &[], &[], false),
                false,
            ),
            _ => false,
        },
        "gh" => gh_subcommand_options_allowlisted(argv),
        "kubectl" => kubectl_options_allowlisted(argv),
        "terraform" => match argv.get(1).map(String::as_str) {
            Some("plan") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "",
                    "",
                    &[
                        "-no-color",
                        "--no-color",
                        "-compact-warnings",
                        "-detailed-exitcode",
                        "-refresh-only",
                        "-help",
                        "--help",
                    ],
                    &["-lock", "-refresh", "-target"],
                    &[],
                    false,
                ),
                false,
            ),
            _ => false,
        },
        "psql" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "tAqX",
                "hpUdc",
                &[
                    "--no-psqlrc",
                    "--csv",
                    "--tuples-only",
                    "--no-align",
                    "--quiet",
                    "--help",
                ],
                &["--host", "--port", "--username", "--dbname", "--command"],
                &[],
                false,
            ),
            false,
        ),
        "swift" => match argv.get(1).map(String::as_str) {
            Some("build" | "test") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new(
                    "vq",
                    "c",
                    &[
                        "--parallel",
                        "--verbose",
                        "--quiet",
                        "--enable-test-discovery",
                        "--help",
                    ],
                    &["--configuration", "--filter", "--target", "--product"],
                    &[],
                    false,
                ),
                false,
            ),
            _ => false,
        },
        "xcodebuild" => xcodebuild_options_allowlisted(args),
        "xcrun" => {
            argv.get(1).map(String::as_str) == Some("simctl")
                && argv.get(2).is_some_and(|sub| {
                    matches!(
                        sub.as_str(),
                        "list"
                            | "boot"
                            | "shutdown"
                            | "launch"
                            | "install"
                            | "terminate"
                            | "io"
                            | "openurl"
                            | "status_bar"
                    )
                })
                && check_options_against_spec(
                    &argv[3..],
                    &OptionSpec::new(
                        "j",
                        "",
                        &["--json", "--console", "--console-pty", "--help"],
                        &[],
                        &[],
                        false,
                    ),
                    false,
                )
        }
        "prisma" => match (
            argv.get(1).map(String::as_str),
            argv.get(2).map(String::as_str),
        ) {
            (Some("migrate"), Some("dev")) => check_options_against_spec(
                &argv[3..],
                &OptionSpec::new(
                    "",
                    "",
                    &["--create-only", "--skip-seed", "--skip-generate", "--help"],
                    &["--name"],
                    &[],
                    false,
                ),
                false,
            ),
            (Some("migrate"), Some("reset")) => check_options_against_spec(
                &argv[3..],
                &OptionSpec::new(
                    "f",
                    "",
                    &["--force", "--skip-seed", "--skip-generate", "--help"],
                    &[],
                    &[],
                    false,
                ),
                false,
            ),
            _ => false,
        },
        "rails" => {
            argv.get(1)
                .is_some_and(|s| matches!(s.as_str(), "db:migrate" | "db:drop"))
                && argv[2..].is_empty()
        }
        "alembic" => match argv.get(1).map(String::as_str) {
            Some("upgrade") => check_options_against_spec(
                &argv[2..],
                &OptionSpec::new("", "", &["--sql", "--help"], &["--tag"], &[], false),
                false,
            ),
            _ => false,
        },
        "dropdb" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "e",
                "hpU",
                &["--if-exists", "--echo", "--help"],
                &["--host", "--port", "--username"],
                &[],
                false,
            ),
            false,
        ),
        "git" => git_subcommand_options_allowlisted(argv),
        // Structural rule B1: any command without an explicit allowlist spec floors at 85
        // (including `docker run`, `docker compose up`, `podman run`, `docker build` per B4).
        _ => false,
    }
}

fn gh_subcommand_options_allowlisted(argv: &[String]) -> bool {
    let sub1 = argv.get(1).map(String::as_str);
    let sub2 = argv.get(2).map(String::as_str);
    match (sub1, sub2) {
        (Some("pr"), Some("view" | "list" | "checks" | "diff")) => check_options_against_spec(
            &argv[3..],
            &OptionSpec::new(
                "w",
                "RLsBql",
                &[
                    "--web",
                    "--comments",
                    "--watch",
                    "--required",
                    "--fail-fast",
                    "--name-only",
                    "--patch",
                    "--draft",
                    "--help",
                ],
                &[
                    "--repo",
                    "--limit",
                    "--state",
                    "--base",
                    "--head",
                    "--author",
                    "--assignee",
                    "--label",
                    "--search",
                    "--json",
                    "--jq",
                    "--color",
                ],
                &[],
                false,
            ),
            false,
        ),
        (
            Some("pr"),
            Some("ready" | "reopen" | "close" | "comment" | "create" | "edit" | "review" | "merge"),
        ) => check_options_against_spec(
            &argv[3..],
            &OptionSpec::new(
                "dFcabtrsmw",
                "RBl",
                &[
                    "--draft",
                    "--undo",
                    "--fill",
                    "--fill-first",
                    "--comment",
                    "--approve",
                    "--request-changes",
                    "--squash",
                    "--merge",
                    "--rebase",
                    "--auto",
                    "--delete-branch",
                    "--delete-local-branch",
                    "--admin",
                    "--web",
                    "--help",
                ],
                &[
                    "--repo",
                    "--title",
                    "--body",
                    "--base",
                    "--head",
                    "--add-label",
                    "--remove-label",
                    "--add-reviewer",
                    "--remove-reviewer",
                    "--add-assignee",
                    "--remove-assignee",
                    "--milestone",
                    "--subject",
                    "--match-head-commit",
                ],
                &[],
                false,
            ),
            false,
        ),
        (Some("run"), Some("view" | "list" | "rerun")) => check_options_against_spec(
            &argv[3..],
            &OptionSpec::new(
                "wv",
                "RLwbu",
                &[
                    "--log",
                    "--log-failed",
                    "--verbose",
                    "--web",
                    "--failed",
                    "--debug",
                    "--help",
                ],
                &[
                    "--repo",
                    "--limit",
                    "--workflow",
                    "--branch",
                    "--user",
                    "--status",
                    "--job",
                    "--json",
                ],
                &[],
                false,
            ),
            false,
        ),
        (Some("issue"), Some("view" | "list" | "edit" | "comment" | "create" | "close")) => {
            check_options_against_spec(
                &argv[3..],
                &OptionSpec::new(
                    "w",
                    "RLsla",
                    &["--web", "--comments", "--help"],
                    &[
                        "--repo",
                        "--limit",
                        "--state",
                        "--label",
                        "--assignee",
                        "--author",
                        "--milestone",
                        "--search",
                        "--json",
                        "--title",
                        "--body",
                        "--add-label",
                        "--remove-label",
                        "--add-assignee",
                        "--remove-assignee",
                        "--reason",
                    ],
                    &[],
                    false,
                ),
                false,
            )
        }
        (Some("release"), Some("create")) => check_options_against_spec(
            &argv[3..],
            &OptionSpec::new(
                "dp",
                "Rtn",
                &[
                    "--draft",
                    "--prerelease",
                    "--generate-notes",
                    "--latest",
                    "--help",
                ],
                &["--repo", "--title", "--notes", "--target"],
                &[],
                false,
            ),
            false,
        ),
        (Some("workflow"), Some("run")) => check_options_against_spec(
            &argv[3..],
            &OptionSpec::new(
                "",
                "RrfF",
                &["--help"],
                &["--repo", "--ref", "--raw-field", "--field"],
                &[],
                false,
            ),
            false,
        ),
        (Some("repo"), Some("fork" | "edit")) => check_options_against_spec(
            &argv[3..],
            &OptionSpec::new(
                "",
                "Rd",
                &["--clone", "--remote", "--default-branch-only", "--help"],
                &[
                    "--repo",
                    "--description",
                    "--homepage",
                    "--org",
                    "--fork-name",
                ],
                &[],
                false,
            ),
            false,
        ),
        (Some("label"), Some("create" | "edit")) => check_options_against_spec(
            &argv[3..],
            &OptionSpec::new(
                "f",
                "Rcd",
                &["--force", "--help"],
                &["--repo", "--color", "--description", "--name"],
                &[],
                false,
            ),
            false,
        ),
        _ => false,
    }
}

fn kubectl_options_allowlisted(argv: &[String]) -> bool {
    let sub = argv.get(1).map(String::as_str);
    match sub {
        Some("get" | "describe" | "logs" | "scale") => check_options_against_spec(
            &argv[2..],
            &OptionSpec::new(
                "Afwp",
                "nolc",
                &[
                    "--all-namespaces",
                    "--follow",
                    "--previous",
                    "--timestamps",
                    "--watch",
                    "--show-labels",
                    "--no-headers",
                    "--help",
                ],
                &[
                    "--namespace",
                    "--output",
                    "--selector",
                    "--container",
                    "--tail",
                    "--since",
                    "--since-time",
                    "--replicas",
                    "--context",
                    "--sort-by",
                ],
                &[],
                false,
            ),
            false,
        ),
        Some("rollout") if argv.get(2).map(String::as_str) == Some("restart") => {
            check_options_against_spec(
                &argv[3..],
                &OptionSpec::new(
                    "",
                    "nl",
                    &["--help"],
                    &["--namespace", "--selector", "--context"],
                    &[],
                    false,
                ),
                false,
            )
        }
        _ => false,
    }
}

fn xcodebuild_options_allowlisted(args: &[String]) -> bool {
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            return false;
        }
        if !a.starts_with('-') {
            // H5: Any `NAME=value` build setting (`SYMROOT`, `DSTROOT`, `OBJROOT`,
            // `CONFIGURATION_BUILD_DIR`, `INSTALL_PATH`, etc.) or `install` action floors at 85.
            if a.contains('=') || matches!(a, "install" | "installsrc" | "installhdrs") {
                return false;
            }
            i += 1;
            continue;
        }
        if matches!(
            a,
            "-scheme"
                | "-workspace"
                | "-project"
                | "-destination"
                | "-configuration"
                | "-sdk"
                | "-target"
                | "-derivedDataPath"
                | "-resultBundlePath"
                | "-archivePath"
        ) {
            i += 2;
            continue;
        }
        if matches!(
            a,
            "-quiet" | "-showBuildSettings" | "-list" | "-version" | "-help"
        ) {
            i += 1;
            continue;
        }
        return false;
    }
    true
}

/// Structural rule H6: returns `true` when `kubectl` reveals Kubernetes Secret values:
/// - `kubectl get secret(s)` / `secret/<name>` / `pods,secrets` with `-o`/`--output` other than `name`
///   (or `--raw` targeting secrets), or
/// - `kubectl describe secret(s)` / `secret/<name>`.
fn kubectl_reveals_secrets(argv: &[String]) -> bool {
    // Locate the kubectl subcommand past any leading global flags (`kubectl -n prod get ...`).
    let mut sub_idx = 1usize;
    while sub_idx < argv.len() {
        let a = argv[sub_idx].as_str();
        if a == "--" {
            return false;
        }
        if matches!(
            a,
            "-n" | "--namespace"
                | "--context"
                | "--kubeconfig"
                | "--user"
                | "--cluster"
                | "--server"
                | "-s"
                | "--token"
                | "--as"
                | "--as-group"
                | "--as-uid"
                | "--cache-dir"
                | "--certificate-authority"
                | "--client-certificate"
                | "--client-key"
                | "--request-timeout"
        ) {
            sub_idx += 2;
            continue;
        }
        if a.starts_with('-') {
            sub_idx += 1;
            continue;
        }
        break;
    }
    let Some(sub) = argv.get(sub_idx).map(String::as_str) else {
        return false;
    };
    if !matches!(sub, "get" | "describe") {
        return false;
    }
    let is_secret_resource = |tok: &str| -> bool {
        let lower = tok.to_ascii_lowercase();
        lower.split(',').any(|part| {
            let p = part.trim();
            p == "secret"
                || p == "secrets"
                || p.starts_with("secret/")
                || p.starts_with("secrets/")
                || p.starts_with("secret.")
                || p.starts_with("secrets.")
        })
    };
    let mut has_secret_resource = false;
    let mut output_fmt: Option<String> = None;
    let mut has_raw_secret = false;
    let mut after_dd = false;
    let mut i = sub_idx + 1;
    while i < argv.len() {
        let a = argv[i].as_str();
        if !after_dd && a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if after_dd {
            if is_secret_resource(a) {
                has_secret_resource = true;
            }
            i += 1;
            continue;
        }
        if a == "-o" || a == "--output" {
            if let Some(val) = argv.get(i + 1) {
                output_fmt = Some(val.clone());
            }
            i += 2;
            continue;
        }
        if let Some(val) = a
            .strip_prefix("--output=")
            .or_else(|| a.strip_prefix("-o").filter(|r| !r.is_empty()))
        {
            output_fmt = Some(val.to_owned());
            i += 1;
            continue;
        }
        if a == "--raw" {
            if argv
                .get(i + 1)
                .is_some_and(|v| v.to_ascii_lowercase().contains("secret"))
            {
                has_raw_secret = true;
            }
            i += 2;
            continue;
        }
        if let Some(val) = a.strip_prefix("--raw=") {
            if val.to_ascii_lowercase().contains("secret") {
                has_raw_secret = true;
            }
            i += 1;
            continue;
        }
        if matches!(
            a,
            "-n" | "--namespace"
                | "-l"
                | "--selector"
                | "-c"
                | "--container"
                | "--context"
                | "--sort-by"
                | "--field-selector"
                | "--kubeconfig"
                | "--user"
                | "--cluster"
        ) {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        if is_secret_resource(a) {
            has_secret_resource = true;
        }
        i += 1;
    }
    if has_raw_secret {
        return true;
    }
    if !has_secret_resource {
        return false;
    }
    if sub == "describe" {
        return true;
    }
    output_fmt
        .as_deref()
        .is_some_and(|fmt| !fmt.eq_ignore_ascii_case("name"))
}

fn git_subcommand_options_allowlisted(argv: &[String]) -> bool {
    let Some(sub) = argv.get(1).map(String::as_str) else {
        return true;
    };
    // Unpeeled global flag (e.g. `git --unknown-global status` or `git --exec-pat=./x status`):
    if sub.starts_with('-') {
        return sub == "--exec-path" && argv.len() == 2;
    }
    let args = &argv[2..];
    match sub {
        "status" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "sbzv",
                "u",
                &[
                    "--short",
                    "--branch",
                    "--porcelain",
                    "--long",
                    "--verbose",
                    "--ignored",
                    "--renames",
                    "--no-renames",
                    "--show-stash",
                    "--ahead-behind",
                    "--no-ahead-behind",
                    "--untracked-files",
                    "--help",
                ],
                &[
                    "--porcelain",
                    "--untracked-files",
                    "--ignored",
                    "--ignore-submodules",
                    "--column",
                ],
                &[
                    "--porcelain",
                    "--untracked-files",
                    "--ignored",
                    "--ignore-submodules",
                    "--column",
                ],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "diff" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "pqsUwWbBz",
                "UCM",
                &[
                    "--cached",
                    "--staged",
                    "--stat",
                    "--numstat",
                    "--shortstat",
                    "--summary",
                    "--patch",
                    "--no-patch",
                    "--raw",
                    "--name-only",
                    "--name-status",
                    "--check",
                    "--compact-summary",
                    "--color",
                    "--no-color",
                    "--color-words",
                    "--word-diff",
                    "--ignore-space-change",
                    "--ignore-all-space",
                    "--ignore-blank-lines",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-index",
                    "--minimal",
                    "--patience",
                    "--histogram",
                    "--full-index",
                    "--binary",
                    "--quiet",
                    "--exit-code",
                    "--no-renames",
                    "--find-renames",
                    "--find-copies",
                    "--relative",
                    "--merge-base",
                    "--no-prefix",
                    "--function-context",
                    "--help",
                ],
                &[
                    "--unified",
                    "--diff-filter",
                    "--output",
                    "--color",
                    "--color-moved",
                    "--color-words",
                    "--word-diff",
                    "--algorithm",
                    "--src-prefix",
                    "--dst-prefix",
                    "--inter-hunk-context",
                    "--relative",
                    "--submodule",
                    "--ignore-submodules",
                ],
                &[
                    "--color",
                    "--color-moved",
                    "--color-words",
                    "--word-diff",
                    "--stat",
                    "--find-renames",
                    "--find-copies",
                    "--relative",
                    "--ignore-submodules",
                    "--submodule",
                ],
                true,
            )
            .with_double_dash_paths(),
            false,
        ),
        "blame" => git_blame_options_allowlisted(args),
        "log" | "reflog" | "show" | "shortlog" | "rev-parse" | "describe" | "rev-list"
        | "ls-files" | "ls-tree" | "merge-base" | "cat-file" | "range-diff" | "diff-tree"
        | "diff-files" | "diff-index" | "whatchanged" | "grep" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "psqwWbBztlrivcEFPHhInqg",
                "noUGSLCMBe",
                &[
                    "--oneline",
                    "--graph",
                    "--decorate",
                    "--no-decorate",
                    "--all",
                    "--stat",
                    "--numstat",
                    "--shortstat",
                    "--name-only",
                    "--name-status",
                    "--patch",
                    "--no-patch",
                    "--raw",
                    "--summary",
                    "--first-parent",
                    "--merges",
                    "--no-merges",
                    "--reverse",
                    "--topo-order",
                    "--date-order",
                    "--abbrev-commit",
                    "--no-abbrev-commit",
                    "--follow",
                    "--no-follow",
                    "--walk-reflogs",
                    "--color",
                    "--no-color",
                    "--parents",
                    "--boundary",
                    "--left-right",
                    "--cherry-pick",
                    "--cherry-mark",
                    "--ancestry-path",
                    "--simplify-by-decoration",
                    "--tags",
                    "--branches",
                    "--remotes",
                    "--show-toplevel",
                    "--abbrev-ref",
                    "--short",
                    "--verify",
                    "--git-dir",
                    "--git-common-dir",
                    "--is-inside-work-tree",
                    "--symbolic-full-name",
                    "--always",
                    "--dirty",
                    "--long",
                    "--exact-match",
                    "--cached",
                    "--others",
                    "--ignored",
                    "--exclude-standard",
                    "--quiet",
                    "--porcelain",
                    "--line-porcelain",
                    "--incremental",
                    "--root",
                    "--count",
                    "--is-ancestor",
                    "--fork-point",
                    "--octopus",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--line-number",
                    "--ignore-case",
                    "--fixed-strings",
                    "--extended-regexp",
                    "--files-with-matches",
                    "--word-regexp",
                    "--invert-match",
                    "--help",
                    "--pretty",
                    "--no-notes",
                ],
                &[
                    "--max-count",
                    "--since",
                    "--after",
                    "--until",
                    "--before",
                    "--author",
                    "--committer",
                    "--grep",
                    "--date",
                    "--glob",
                    "--exclude",
                    "--skip",
                    "--output",
                    "--diff-filter",
                    "--unified",
                    "--decorate",
                ],
                &[
                    "--color",
                    "--decorate",
                    "--pretty",
                    "--format",
                    "--stat",
                    "--dirty",
                    "--abbrev",
                    "--abbrev-ref",
                ],
                true,
            )
            .with_double_dash_paths(),
            false,
        ),
        "fetch" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "afknpPqtv46",
                "j",
                &[
                    "--all",
                    "--append",
                    "--atomic",
                    "--dry-run",
                    "--force",
                    "--keep",
                    "--multiple",
                    "--no-auto-gc",
                    "--no-auto-maintenance",
                    "--no-write-fetch-head",
                    "--prune",
                    "--prune-tags",
                    "--no-tags",
                    "--tags",
                    "--quiet",
                    "--verbose",
                    "--progress",
                    "--no-progress",
                    "--unshallow",
                    "--update-shallow",
                    "--ipv4",
                    "--ipv6",
                    "--stdin",
                    "--set-upstream",
                    "--show-forced-updates",
                    "--no-show-forced-updates",
                    "--help",
                ],
                &[
                    "--depth",
                    "--deepen",
                    "--shallow-since",
                    "--shallow-exclude",
                    "--negotiation-tip",
                    "--refmap",
                    "--jobs",
                    "--filter",
                    "--recurse-submodules",
                    "--submodule-prefix",
                    "--server-option",
                ],
                &["--recurse-submodules"],
                false,
            ),
            false,
        ),
        "ls-remote" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "htq",
                "",
                &[
                    "--heads",
                    "--branches",
                    "--tags",
                    "--refs",
                    "--quiet",
                    "--exit-code",
                    "--get-url",
                    "--symref",
                    "--help",
                ],
                &["--sort", "--server-option"],
                &[],
                false,
            ),
            false,
        ),
        "pull" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "fqvr",
                "sX",
                &[
                    "--quiet",
                    "--verbose",
                    "--rebase",
                    "--no-rebase",
                    "--ff",
                    "--no-ff",
                    "--ff-only",
                    "--squash",
                    "--no-squash",
                    "--commit",
                    "--no-commit",
                    "--edit",
                    "--no-edit",
                    "--autostash",
                    "--no-autostash",
                    "--stat",
                    "--no-stat",
                    "--log",
                    "--no-log",
                    "--allow-unrelated-histories",
                    "--all",
                    "--prune",
                    "--tags",
                    "--no-tags",
                    "--force",
                    "--progress",
                    "--no-progress",
                    "--help",
                ],
                &[
                    "--strategy",
                    "--strategy-option",
                    "--depth",
                    "--deepen",
                    "--jobs",
                    "--recurse-submodules",
                    "--server-option",
                ],
                &["--rebase", "--recurse-submodules"],
                false,
            ),
            false,
        ),
        "add" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "nvfipueAN",
                "",
                &[
                    "--dry-run",
                    "--verbose",
                    "--force",
                    "--interactive",
                    "--patch",
                    "--update",
                    "--all",
                    "--no-ignore-removal",
                    "--no-all",
                    "--ignore-removal",
                    "--intent-to-add",
                    "--refresh",
                    "--ignore-errors",
                    "--ignore-missing",
                    "--renormalize",
                    "--sparse",
                    "--help",
                ],
                &["--chmod"],
                &[],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "commit" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "apqvsSeao",
                "mFtcC",
                &[
                    "--all",
                    "--patch",
                    "--reset-author",
                    "--short",
                    "--branch",
                    "--porcelain",
                    "--long",
                    "--null",
                    "--signoff",
                    "--no-signoff",
                    "--no-edit",
                    "--edit",
                    "--amend",
                    "--no-post-rewrite",
                    "--include",
                    "--only",
                    "--allow-empty",
                    "--allow-empty-message",
                    "--verbose",
                    "--quiet",
                    "--dry-run",
                    "--status",
                    "--no-status",
                    "--gpg-sign",
                    "--no-gpg-sign",
                    "--no-verify",
                    "--verify",
                    "--help",
                ],
                &[
                    "--message",
                    "--file",
                    "--template",
                    "--author",
                    "--date",
                    "--cleanup",
                    "--trailer",
                    "--fixup",
                    "--squash",
                    "--reuse-message",
                    "--reedit-message",
                    "--gpg-sign",
                ],
                &["--gpg-sign", "--cleanup", "--untracked-files"],
                false,
            ),
            false,
        ),
        "switch" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "dqfmt",
                "cC",
                &[
                    "--detach",
                    "--guess",
                    "--no-guess",
                    "--force",
                    "--discard-changes",
                    "--merge",
                    "--quiet",
                    "--progress",
                    "--no-progress",
                    "--track",
                    "--no-track",
                    "--ignore-other-worktrees",
                    "--recurse-submodules",
                    "--no-recurse-submodules",
                    "--help",
                ],
                &["--create", "--force-create", "--conflict", "--orphan"],
                &["--track"],
                false,
            ),
            false,
        ),
        "branch" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "alrvdDfmMcuq",
                "t",
                &[
                    "--list",
                    "--all",
                    "--remotes",
                    "--verbose",
                    "--delete",
                    "--force",
                    "--move",
                    "--copy",
                    "--create-reflog",
                    "--show-current",
                    "--merged",
                    "--no-merged",
                    "--contains",
                    "--no-contains",
                    "--track",
                    "--no-track",
                    "--unset-upstream",
                    "--quiet",
                    "--color",
                    "--no-color",
                    "--help",
                ],
                &[
                    "--sort",
                    "--format",
                    "--points-at",
                    "--set-upstream-to",
                    "--merged",
                    "--no-merged",
                    "--contains",
                    "--no-contains",
                    "--abbrev",
                ],
                &["--color", "--track", "--abbrev"],
                false,
            ),
            false,
        ),
        "stash" => {
            if matches!(args.first().map(String::as_str), Some("list" | "show")) {
                check_options_against_spec(
                    &args[1..],
                    &OptionSpec::new(
                        "",
                        "",
                        &[
                            "--oneline",
                            "--pretty",
                            "--stat",
                            "--name-only",
                            "--color",
                            "--no-color",
                            "--help",
                        ],
                        &[],
                        &["--format", "--pretty", "--color", "--stat"],
                        false,
                    ),
                    false,
                )
            } else {
                check_options_against_spec(
                    args,
                    &OptionSpec::new(
                        "pkiqS",
                        "m",
                        &[
                            "--patch",
                            "--keep-index",
                            "--no-keep-index",
                            "--index",
                            "--quiet",
                            "--staged",
                            "--stat",
                            "--help",
                        ],
                        &["--message"],
                        &[],
                        false,
                    ),
                    false,
                )
            }
        }
        "tag" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "asudfvl",
                "mFn",
                &[
                    "--annotate",
                    "--sign",
                    "--no-sign",
                    "--delete",
                    "--verify",
                    "--list",
                    "--force",
                    "--contains",
                    "--no-contains",
                    "--merged",
                    "--no-merged",
                    "--help",
                ],
                &[
                    "--message",
                    "--file",
                    "--local-user",
                    "--cleanup",
                    "--sort",
                    "--format",
                    "--points-at",
                    "--contains",
                    "--no-contains",
                    "--merged",
                    "--no-merged",
                ],
                &[],
                false,
            ),
            false,
        ),
        "push" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "fnquv46",
                "",
                &[
                    "--tags",
                    "--dry-run",
                    "--porcelain",
                    "--delete",
                    "--force",
                    "--force-with-lease",
                    "--force-if-includes",
                    "--set-upstream",
                    "--prune",
                    "--quiet",
                    "--verbose",
                    "--progress",
                    "--no-progress",
                    "--no-verify",
                    "--verify",
                    "--atomic",
                    "--signed",
                    "--no-signed",
                    "--ipv4",
                    "--ipv6",
                    "--help",
                ],
                &["--force-with-lease", "--recurse-submodules"],
                &["--force-with-lease", "--signed", "--recurse-submodules"],
                false,
            ),
            false,
        ),
        "worktree" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "fdq",
                "bB",
                &[
                    "--force",
                    "--detach",
                    "--checkout",
                    "--no-checkout",
                    "--guess-remote",
                    "--no-guess-remote",
                    "--track",
                    "--no-track",
                    "--lock",
                    "--quiet",
                    "--porcelain",
                    "--verbose",
                    "--dry-run",
                    "--help",
                ],
                &["--reason", "--expire", "--orphan"],
                &[],
                false,
            ),
            false,
        ),
        "checkout" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "fqmtpl",
                "bB",
                &[
                    "--quiet",
                    "--progress",
                    "--no-progress",
                    "--force",
                    "--ours",
                    "--theirs",
                    "--track",
                    "--no-track",
                    "--detach",
                    "--merge",
                    "--patch",
                    "--guess",
                    "--no-guess",
                    "--recurse-submodules",
                    "--no-recurse-submodules",
                    "--help",
                ],
                &["--conflict", "--orphan"],
                &["--track"],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "reset" | "restore" | "clean" | "cherry-pick" | "merge" | "rebase" | "remote" | "rm"
        | "mv" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "qvfndixpSWrkmc",
                "sX",
                &[
                    "--soft",
                    "--mixed",
                    "--hard",
                    "--merge",
                    "--keep",
                    "--quiet",
                    "--verbose",
                    "--force",
                    "--dry-run",
                    "--staged",
                    "--worktree",
                    "--continue",
                    "--abort",
                    "--skip",
                    "--no-commit",
                    "--ff",
                    "--no-ff",
                    "--ff-only",
                    "--squash",
                    "--autostash",
                    "--no-autostash",
                    "--cached",
                    "--recursive",
                    "--ignore-unmatch",
                    "--help",
                ],
                &["--source", "--strategy", "--strategy-option", "--onto"],
                &[],
                false,
            )
            .with_double_dash_paths(),
            false,
        ),
        "config" => check_options_against_spec(
            args,
            &OptionSpec::new(
                "lz",
                "f",
                &[
                    "--get",
                    "--get-all",
                    "--list",
                    "--local",
                    "--worktree",
                    "--no-includes",
                    "--show-origin",
                    "--show-scope",
                    "--null",
                    "--name-only",
                    "--help",
                ],
                &["--file"],
                &[],
                false,
            ),
            false,
        ),
        _ => false,
    }
}

/// Extracts file paths read by `git commit` / `git tag` (`-F`/`--file`/`-t`/`--template` and
/// git long-option abbreviations like `--fil=` / `--templ=`) and `git diff`/`log`/`show`
/// (`-O <file>`, `-O<file>`, `--orderfile <file>`, `--orderfile=<file>`).
fn extract_git_commit_read_files(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let Some(sub) = argv.get(1).map(String::as_str) else {
        return out;
    };
    let is_diff_like = matches!(
        sub,
        "diff" | "log" | "show" | "diff-tree" | "diff-files" | "diff-index" | "whatchanged"
    );
    if !matches!(sub, "commit" | "tag") && !is_diff_like {
        return out;
    }
    let is_read_file_long = |name: &str| -> bool {
        (matches!(sub, "commit" | "tag") && name.len() >= 3 && "file".starts_with(name))
            || (sub == "commit" && name.len() >= 4 && "template".starts_with(name))
            || (is_diff_like && name.len() >= 5 && "orderfile".starts_with(name))
    };
    let mut i = 2usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            break;
        }
        if (matches!(sub, "commit" | "tag") && matches!(a, "-F" | "--file"))
            || (sub == "commit" && matches!(a, "-t" | "--template"))
            || (is_diff_like && matches!(a, "-O" | "--orderfile"))
        {
            if let Some(f) = argv.get(i + 1) {
                if f != "-" && f != "/dev/null" {
                    out.push(f.clone());
                }
            }
            i += 2;
            continue;
        }
        if let Some(rest) = a.strip_prefix("--") {
            if let Some((opt_name, f)) = rest.split_once('=') {
                if is_read_file_long(opt_name) && !f.is_empty() && f != "-" && f != "/dev/null" {
                    out.push(f.to_owned());
                }
                i += 1;
                continue;
            }
            if is_read_file_long(rest) {
                if let Some(f) = argv.get(i + 1) {
                    if f != "-" && f != "/dev/null" {
                        out.push(f.clone());
                    }
                }
                i += 2;
                continue;
            }
        }
        if matches!(sub, "commit" | "tag") {
            if let Some(f) = a.strip_prefix("-F").filter(|r| !r.is_empty()) {
                if f != "-" && f != "/dev/null" {
                    out.push(f.to_owned());
                }
            }
        }
        if is_diff_like {
            if let Some(f) = a.strip_prefix("-O").filter(|r| !r.is_empty()) {
                if f != "-" && f != "/dev/null" {
                    out.push(f.to_owned());
                }
            }
        }
        i += 1;
    }
    out
}

/// Extracts the destination directory of `git worktree add <path> [commit-ish]`.
fn extract_git_worktree_add_target(argv: &[String]) -> Option<String> {
    if argv.get(1).map(String::as_str) != Some("worktree")
        || argv.get(2).map(String::as_str) != Some("add")
    {
        return None;
    }
    let mut i = 3usize;
    let mut after_dd = false;
    while i < argv.len() {
        let a = argv[i].as_str();
        if !after_dd && a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && a.starts_with('-') {
            if matches!(a, "-b" | "-B" | "--reason") {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        return Some(a.to_owned());
    }
    None
}

/// Extracts `--pre <cmd>` / `--pre=<cmd>` commands from `rg` (excluding `--pre-glob`).
fn extract_rg_pre_commands(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            break;
        }
        if a == "--pre" {
            if let Some(c) = argv.get(i + 1) {
                out.push(c.clone());
            }
            i += 2;
            continue;
        }
        if let Some(c) = a.strip_prefix("--pre=") {
            if !c.is_empty() {
                out.push(c.to_owned());
            }
        }
        i += 1;
    }
    out
}

/// Extracts command-executing flags from `tar`/`bsdtar`/`gtar`/`zip`/`split` (`--to-command`,
/// `--use-compress-program`, `-I`, `--checkpoint-action=exec=...`, `--rsh-command`,
/// `zip -T -TT/--unzip-command`, `split --filter=...`).
fn extract_archive_and_split_exec_commands(cmd0: &str, argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    match cmd0 {
        "tar" | "bsdtar" | "gtar" => {
            let mut i = 1usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if a == "--" {
                    break;
                }
                if matches!(
                    a,
                    "-I" | "--use-compress-program"
                        | "--to-command"
                        | "--rsh-command"
                        | "--checkpoint-action"
                ) {
                    if let Some(c) = argv.get(i + 1) {
                        let cmd = c.strip_prefix("exec=").unwrap_or(c);
                        out.push(cmd.to_owned());
                    }
                    i += 2;
                    continue;
                }
                for prefix in [
                    "--use-compress-program=",
                    "--to-command=",
                    "--rsh-command=",
                    "--checkpoint-action=exec=",
                    "--checkpoint-action=",
                ] {
                    if let Some(c) = a.strip_prefix(prefix) {
                        if !c.is_empty() {
                            out.push(c.to_owned());
                        }
                        break;
                    }
                }
                if let Some(c) = a.strip_prefix("-I").filter(|r| !r.is_empty()) {
                    out.push(c.to_owned());
                }
                i += 1;
            }
        }
        "zip" => {
            let mut i = 1usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if a == "--" {
                    break;
                }
                if matches!(a, "-TT" | "--unzip-command") {
                    if let Some(c) = argv.get(i + 1) {
                        out.push(c.clone());
                    }
                    i += 2;
                    continue;
                }
                if let Some(c) = a.strip_prefix("--unzip-command=") {
                    if !c.is_empty() {
                        out.push(c.to_owned());
                    }
                }
                i += 1;
            }
        }
        "split" => {
            let mut i = 1usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if a == "--" {
                    break;
                }
                if a == "--filter" {
                    if let Some(c) = argv.get(i + 1) {
                        out.push(c.clone());
                    }
                    i += 2;
                    continue;
                }
                if let Some(c) = a.strip_prefix("--filter=") {
                    if !c.is_empty() {
                        out.push(c.to_owned());
                    }
                }
                i += 1;
            }
        }
        _ => {}
    }
    out
}

/// Returns true if `tar` / `bsdtar` / `gtar` is creating an archive (`-c`, `czf`, `--create`).
fn is_tar_create(cmd0: &str, argv: &[String]) -> bool {
    matches!(cmd0, "tar" | "bsdtar" | "gtar")
        && !is_archive_extraction_command(cmd0, argv)
        && argv.iter().skip(1).enumerate().any(|(idx, a)| {
            a == "--create"
                || (!a.starts_with("--") && short_flag_contains(a, 'c'))
                || (idx == 0
                    && !a.starts_with('-')
                    && a.bytes().all(|b| b.is_ascii_alphanumeric())
                    && a.contains('c'))
        })
}

/// Returns true if `tar` / `bsdtar` / `gtar` is listing an archive (`-t`, `tzf`, `--list`).
fn is_tar_list(cmd0: &str, argv: &[String]) -> bool {
    matches!(cmd0, "tar" | "bsdtar" | "gtar")
        && !is_archive_extraction_command(cmd0, argv)
        && !is_tar_create(cmd0, argv)
        && argv.iter().skip(1).enumerate().any(|(idx, a)| {
            a == "--list"
                || (!a.starts_with("--") && short_flag_contains(a, 't'))
                || (idx == 0
                    && !a.starts_with('-')
                    && a.bytes().all(|b| b.is_ascii_alphanumeric())
                    && a.contains('t'))
        })
}

/// Extracts `(archive_file, positional_sources)` from `tar`/`bsdtar`/`gtar`.
fn parse_tar_file_and_sources(argv: &[String]) -> (Option<String>, Vec<String>) {
    let mut archive: Option<String> = None;
    let mut sources = Vec::new();
    let mut after_dd = false;
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if !after_dd && a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd
            && i == 1
            && !a.starts_with('-')
            && a.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            // Bundled old-style tar flags like `czf out.tgz src` or `tzf out.tgz`.
            if a.contains('f') {
                if let Some(f) = argv.get(i + 1) {
                    if f != "-" && f != "/dev/null" {
                        archive = Some(f.clone());
                    }
                }
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if !after_dd && a.starts_with('-') {
            if matches!(a, "-f" | "--file") {
                if let Some(f) = argv.get(i + 1) {
                    if f != "-" && f != "/dev/null" {
                        archive = Some(f.clone());
                    }
                }
                i += 2;
                continue;
            }
            if let Some(f) = a.strip_prefix("--file=") {
                if f != "-" && f != "/dev/null" {
                    archive = Some(f.to_owned());
                }
                i += 1;
                continue;
            }
            if let Some((f, consumed)) = extract_clustered_short_opt_value(a, 'f', argv.get(i + 1))
            {
                if f != "-" && f != "/dev/null" {
                    archive = Some(f);
                }
                i += if consumed { 2 } else { 1 };
                continue;
            }
            if matches!(
                a,
                "-C" | "--directory"
                    | "-I"
                    | "--use-compress-program"
                    | "--to-command"
                    | "--exclude"
                    | "-X"
                    | "--exclude-from"
                    | "-T"
                    | "--files-from"
            ) {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        sources.push(a.to_owned());
        i += 1;
    }
    (archive, sources)
}

/// Extracts `(output_zip, sources)` from `zip`.
fn parse_zip_output_and_sources(argv: &[String]) -> (Option<String>, Vec<String>) {
    let mut after_dd = false;
    let mut positional = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if !after_dd && a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && a.starts_with('-') {
            if matches!(a, "-x" | "-i" | "-b" | "-t" | "-tt" | "-TT" | "-P" | "-n") {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        positional.push(a.to_owned());
        i += 1;
    }
    if positional.is_empty() {
        (None, Vec::new())
    } else {
        let out = positional[0].clone();
        let srcs = positional[1..].to_vec();
        (Some(out), srcs)
    }
}

/// Extracts source paths from copy, move, and archive-create commands (`cp`, `mv`, `install`,
/// `rsync`, `tar -c`, `zip`) so every source is routed through `classify_read` (catching on-disk
/// symlinks to secrets or outside files like `cp -r link/.ssh leak`, `cp -rL link/ x`, `tar czf o.tgz link/`).
fn extract_copy_move_archive_sources(cmd0: &str, argv: &[String]) -> Vec<String> {
    match cmd0 {
        "cp" | "mv" | "install" => {
            let mut after_dd = false;
            let mut has_target_dir = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(arg, "-t" | "--target-directory") {
                        has_target_dir = true;
                        i += 2;
                        continue;
                    }
                    if arg.starts_with("--target-directory=") {
                        has_target_dir = true;
                        i += 1;
                        continue;
                    }
                    if let Some((_, consumed)) =
                        extract_clustered_short_opt_value(arg, 't', argv.get(i + 1))
                    {
                        has_target_dir = true;
                        i += if consumed { 2 } else { 1 };
                        continue;
                    }
                    if (cmd0 == "install" && matches!(arg, "-m" | "-o" | "-g" | "-S"))
                        || (matches!(cmd0, "cp" | "mv") && matches!(arg, "-S" | "--suffix"))
                    {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            if has_target_dir {
                positional
            } else if positional.len() >= 2 {
                positional[..positional.len() - 1].to_vec()
            } else {
                Vec::new()
            }
        }
        "rsync" => {
            let mut after_dd = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(
                        arg,
                        "-e" | "--rsh"
                            | "-T"
                            | "--temp-dir"
                            | "-f"
                            | "--filter"
                            | "--exclude"
                            | "--include"
                            | "--exclude-from"
                            | "--include-from"
                            | "--files-from"
                            | "--chmod"
                            | "--chown"
                            | "--bwlimit"
                            | "--log-file"
                            | "--link-dest"
                            | "--compare-dest"
                            | "--copy-dest"
                            | "--backup-dir"
                            | "--suffix"
                            | "--partial-dir"
                            | "--out-format"
                            | "--port"
                            | "--password-file"
                    ) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            if positional.len() >= 2 {
                positional[..positional.len() - 1]
                    .iter()
                    .filter(|s| {
                        !s.starts_with("rsync://")
                            && !(s.contains(':') && !s.starts_with('/') && !s.starts_with('~'))
                    })
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            }
        }
        "tar" | "bsdtar" | "gtar" if is_tar_create(cmd0, argv) => {
            parse_tar_file_and_sources(argv).1
        }
        "tar" | "bsdtar" | "gtar" if is_tar_list(cmd0, argv) => {
            parse_tar_file_and_sources(argv).0.into_iter().collect()
        }
        "zip" => parse_zip_output_and_sources(argv).1,
        _ => Vec::new(),
    }
}

/// For `ln -s <target> <link>`, returns `<target>` if it resolves outside the run folder
/// (since creating a symlink pointing outside the run is itself an escape hatch).
fn extract_ln_symlink_targets(argv: &[String]) -> Vec<String> {
    if !ln_is_symbolic(argv) {
        return Vec::new();
    }
    let mut after_dd = false;
    let mut has_target_dir = false;
    let mut positional = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if !after_dd && arg == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && arg.starts_with('-') {
            if matches!(arg, "-t" | "--target-directory") {
                has_target_dir = true;
                i += 2;
                continue;
            }
            if arg.starts_with("--target-directory=") {
                has_target_dir = true;
                i += 1;
                continue;
            }
            if let Some((_, consumed)) =
                extract_clustered_short_opt_value(arg, 't', argv.get(i + 1))
            {
                has_target_dir = true;
                i += if consumed { 2 } else { 1 };
                continue;
            }
            if matches!(arg, "-S" | "--suffix") {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        positional.push(arg.to_owned());
        i += 1;
    }
    if has_target_dir {
        positional
    } else if positional.len() >= 2 {
        positional[..positional.len() - 1].to_vec()
    } else {
        positional
    }
}

/// Extracts embedded shell commands from `osascript -e 'do shell script "..."'`.
fn extract_osascript_shell_scripts(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        let script = if a == "-e" {
            i += 2;
            argv.get(i - 1).map(String::as_str)
        } else if let Some(s) = a.strip_prefix("-e").filter(|r| !r.is_empty()) {
            i += 1;
            Some(s)
        } else {
            i += 1;
            None
        };
        let Some(expr) = script else {
            continue;
        };
        let lower = expr.to_ascii_lowercase();
        let needle = "do shell script";
        let mut pos = 0usize;
        while let Some(rel) = lower[pos..].find(needle) {
            let mut k = pos + rel + needle.len();
            let bytes = expr.as_bytes();
            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            if let Some(&q) = bytes.get(k).filter(|&&b| b == b'"' || b == b'\'') {
                k += 1;
                let mut extracted = String::new();
                while k < bytes.len() {
                    if bytes[k] == b'\\' && k + 1 < bytes.len() {
                        extracted.push(bytes[k + 1] as char);
                        k += 2;
                        continue;
                    }
                    if bytes[k] == q {
                        k += 1;
                        break;
                    }
                    extracted.push(bytes[k] as char);
                    k += 1;
                }
                if !extracted.trim().is_empty() {
                    out.push(extracted);
                }
            }
            pos = k.max(pos + rel + needle.len());
        }
    }
    out
}

/// Returns the operand paths to walk when a recursive command follows symlinks (`grep -R`,
/// `rg -L`/`--follow`, `find -L`/`-follow`, `cp -rL`, `tar -h`/`-L`, `rsync -aL`, and `zip -r`
/// without `-y`). Plain `grep -r` (no link following) returns `None`.
fn recursive_link_follow_operands(cmd0: &str, argv: &[String]) -> Option<Vec<String>> {
    match cmd0 {
        "grep" | "egrep" | "fgrep" => {
            let mut recursive = false;
            let mut follows = false;
            for a in argv.iter().skip(1).take_while(|a| a.as_str() != "--") {
                if a == "--dereference-recursive"
                    || (!a.starts_with("--") && short_flag_contains(a, 'R'))
                {
                    recursive = true;
                    follows = true;
                }
                if a == "--recursive" || (!a.starts_with("--") && short_flag_contains(a, 'r')) {
                    recursive = true;
                }
                // BSD grep `-S` follows symlinks when recursing (`grep -rS` / `grep -r -S`).
                if !a.starts_with("--") && short_flag_contains(a, 'S') {
                    follows = true;
                }
            }
            if recursive && follows {
                let mut paths = extract_read_command_paths("grep", argv);
                if paths.is_empty() {
                    paths.push(".".to_owned());
                }
                Some(paths)
            } else {
                None
            }
        }
        "rg" => {
            let follows = argv
                .iter()
                .skip(1)
                .any(|a| a == "--follow" || (!a.starts_with("--") && short_flag_contains(a, 'L')));
            if follows {
                let mut paths = extract_read_command_paths("rg", argv);
                if paths.is_empty() {
                    paths.push(".".to_owned());
                }
                Some(paths)
            } else {
                None
            }
        }
        "find" => {
            let follows = argv.iter().skip(1).any(|a| {
                a == "-L" || a == "-follow" || (!a.starts_with("--") && short_flag_contains(a, 'L'))
            });
            if follows {
                Some(extract_find_start_paths(argv))
            } else {
                None
            }
        }
        "cp" => {
            // H15: On macOS/BSD (`man cp`), `-r` is a synonym for `-RL` (follows all symlinks in
            // the tree unless overridden by `-P`/`-a`), and `-R` without `-P` (`-RH`/`-RL`/default)
            // may follow command-line symlinks. Treat any `-r`/`-R`/`--recursive` without a trailing
            // `-P`/`--no-dereference`/`-a`/`--archive` as link-following.
            let mut recursive = false;
            let mut follows = false;
            for a in argv.iter().skip(1).take_while(|a| a.as_str() != "--") {
                if a == "--recursive" {
                    recursive = true;
                    follows = true;
                } else if a == "--archive" || a == "--no-dereference" {
                    if a == "--archive" {
                        recursive = true;
                    }
                    follows = false;
                } else if a == "--dereference" {
                    follows = true;
                } else if a.starts_with('-') && !a.starts_with("--") {
                    for ch in a.chars().skip(1) {
                        match ch {
                            'r' | 'R' => {
                                recursive = true;
                                follows = true;
                            }
                            'L' | 'H' => {
                                follows = true;
                            }
                            'P' => {
                                follows = false;
                            }
                            'a' => {
                                recursive = true;
                                follows = false;
                            }
                            _ => {}
                        }
                    }
                }
            }
            if recursive && follows {
                Some(extract_copy_move_archive_sources("cp", argv))
            } else {
                None
            }
        }
        "tar" | "bsdtar" | "gtar" if is_tar_create(cmd0, argv) => {
            let follows = argv.iter().skip(1).enumerate().any(|(idx, a)| {
                a == "--dereference"
                    || (!a.starts_with("--")
                        && (short_flag_contains(a, 'h') || short_flag_contains(a, 'L')))
                    || (idx == 0
                        && !a.starts_with('-')
                        && a.bytes().all(|b| b.is_ascii_alphanumeric())
                        && (a.contains('h') || a.contains('L')))
            });
            if follows {
                Some(extract_copy_move_archive_sources(cmd0, argv))
            } else {
                None
            }
        }
        "rsync" => {
            let follows = argv.iter().skip(1).any(|a| {
                matches!(
                    a.as_str(),
                    "--copy-links" | "--copy-unsafe-links" | "--copy-dirlinks" | "--keep-dirlinks"
                ) || (!a.starts_with("--")
                    && (short_flag_contains(a, 'L')
                        || short_flag_contains(a, 'k')
                        || short_flag_contains(a, 'K')))
            });
            if follows {
                Some(extract_copy_move_archive_sources("rsync", argv))
            } else {
                None
            }
        }
        "zip" => {
            let keeps_symlinks = argv.iter().skip(1).any(|a| {
                a == "--symlinks" || (!a.starts_with("--") && short_flag_contains(a, 'y'))
            });
            let recursive = argv.iter().skip(1).any(|a| {
                a == "--recurse-paths" || (!a.starts_with("--") && short_flag_contains(a, 'r'))
            });
            if recursive && !keeps_symlinks {
                Some(extract_copy_move_archive_sources("zip", argv))
            } else {
                None
            }
        }
        "ls" => {
            let mut recursive = false;
            let mut follows = false;
            let mut after_dd = false;
            for a in argv.iter().skip(1) {
                if !after_dd && a == "--" {
                    after_dd = true;
                    continue;
                }
                if after_dd {
                    continue;
                }
                if a == "--recursive" || (!a.starts_with("--") && short_flag_contains(a, 'R')) {
                    recursive = true;
                }
                if a == "--dereference"
                    || a == "--dereference-command-line"
                    || (!a.starts_with("--")
                        && (short_flag_contains(a, 'L') || short_flag_contains(a, 'H')))
                {
                    follows = true;
                }
            }
            if recursive && follows {
                let mut paths = extract_read_command_paths("ls", argv);
                if paths.is_empty() {
                    paths.push(".".to_owned());
                }
                Some(paths)
            } else {
                None
            }
        }
        "chmod" | "chown" | "chgrp" => {
            let mut follows = false;
            let mut after_dd = false;
            for a in argv.iter().skip(1) {
                if !after_dd && a == "--" {
                    after_dd = true;
                    continue;
                }
                if after_dd {
                    continue;
                }
                if a == "--dereference"
                    || (!a.starts_with("--")
                        && (short_flag_contains(a, 'L') || short_flag_contains(a, 'H')))
                {
                    follows = true;
                    break;
                }
            }
            if follows {
                let dests = extract_write_destinations(cmd0, argv);
                if dests.is_empty() {
                    None
                } else {
                    Some(dests)
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Performs a bounded BFS over operand directory trees for recursive link-following commands.
/// Any nested symlink escaping the run/project escalates to `fs.read.outside` (90) or
/// `fs.read.secrets` (101); exceeding `MAX_SYMLINK_WALK_ENTRIES` conservatively returns 90.
/// Results are memoized per canonical root within a single classification.
fn walk_for_escaping_symlinks(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    operands: &[String],
    elevated: bool,
    resolver: &dyn LevelResolver,
) -> Option<Classification> {
    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    let mut best: Option<Classification> = None;

    let mut consider = |mut c: Classification| -> bool {
        if c.level > 1 {
            c.elevated |= elevated;
            if c.elevated {
                c.traits.insert(ActionTrait::Elevated);
            }
            if best.as_ref().is_none_or(|b| c.level > b.level) {
                best = Some(c);
            }
        }
        best.as_ref().is_some_and(|b| b.level >= ALWAYS_HUMAN)
    };

    let outcome_to_cls = |outcome: SymlinkWalkOutcome| -> Option<Classification> {
        let action_id = match outcome {
            SymlinkWalkOutcome::Clean => return None,
            SymlinkWalkOutcome::Outside => "fs.read.outside",
            SymlinkWalkOutcome::Sensitive => "fs.read.secrets",
        };
        matrix.action_by_id(action_id).map(|act| {
            build_classification(
                matrix,
                act,
                resolver,
                MatchedBy::Rule,
                0,
                1,
                elevated,
                false,
            )
        })
    };

    let walk_started = ctx
        .eval_state
        .lock()
        .ok()
        .map(|mut s| *s.walk_started.get_or_insert_with(std::time::Instant::now));

    let mut seen_roots: BTreeSet<PathBuf> = BTreeSet::new();
    for op in operands {
        for r in resolve_logical_paths_ctx(op, cwd, ctx) {
            if r.unplaceable {
                continue;
            }
            if ctx.cached_is_symlink(&r.raw_joined) {
                let raw_s = r.raw_joined.to_string_lossy().into_owned();
                let cls = classify_read_single(matrix, ctx, &raw_s, &r, resolver);
                if consider(cls) {
                    return best;
                }
            }
            // Only walk directory trees that currently sit inside `run`; paths already outside
            // `run` are already escalated by `classify_read` and need not be traversed on disk.
            if infer_path_scope(&r, ctx) != Some("run") {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&r.raw_joined) else {
                continue;
            };
            if !meta.is_dir() {
                continue;
            }
            let root_key = ctx
                .cached_canonicalize(&r.raw_joined)
                .unwrap_or_else(|| r.path.clone());
            if !seen_roots.insert(root_key.clone()) {
                continue;
            }
            if let Some(cached) = ctx
                .eval_state
                .lock()
                .ok()
                .and_then(|s| s.symlink_walk_cache.get(&root_key).copied())
            {
                if let Some(cls) = outcome_to_cls(cached) {
                    if consider(cls) {
                        return best;
                    }
                }
                continue;
            }

            let mut queue: VecDeque<PathBuf> = VecDeque::new();
            let mut visited_dirs: BTreeSet<PathBuf> = BTreeSet::new();
            let mut visited_entries: usize = 0;
            let mut root_outcome = SymlinkWalkOutcome::Clean;
            visited_dirs.insert(root_key.clone());
            queue.push_back(r.raw_joined);

            'bfs: while let Some(dir) = queue.pop_front() {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    visited_entries += 1;
                    let timed_out = (visited_entries & 255) == 0
                        && walk_started
                            .is_some_and(|t| t.elapsed().as_millis() >= MAX_WALK_DURATION_MS);
                    if visited_entries > MAX_SYMLINK_WALK_ENTRIES || timed_out {
                        if root_outcome == SymlinkWalkOutcome::Clean {
                            root_outcome = SymlinkWalkOutcome::Outside;
                        }
                        break 'bfs;
                    }
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    let ep = entry.path();
                    if ft.is_symlink() {
                        let ep_s = ep.to_string_lossy().into_owned();
                        let er = ResolvedPath {
                            path: normalize_path(&ep),
                            raw_joined: ep.clone(),
                            unplaceable: false,
                            expanded_raw: ep_s.clone(),
                        };
                        let cls = classify_read_single(matrix, ctx, &ep_s, &er, resolver);
                        let is_inside = cls.level <= 1;
                        if cls.level >= ALWAYS_HUMAN {
                            root_outcome = SymlinkWalkOutcome::Sensitive;
                            break 'bfs;
                        } else if cls.level > 1 && root_outcome == SymlinkWalkOutcome::Clean {
                            root_outcome = SymlinkWalkOutcome::Outside;
                        }
                        // Follow in-run directory symlinks too so chained symlinks (`a -> b`, `b/hl -> ~`) are caught.
                        if is_inside {
                            if let Some(canon) = ctx.cached_canonicalize(&ep) {
                                if canon.is_dir() && visited_dirs.insert(canon.clone()) {
                                    queue.push_back(canon);
                                }
                            }
                        }
                    } else if ft.is_dir() && visited_dirs.insert(ep.clone()) {
                        queue.push_back(ep);
                    }
                }
            }

            if let Ok(mut s) = ctx.eval_state.lock() {
                s.symlink_walk_cache.insert(root_key, root_outcome);
            }
            if let Some(cls) = outcome_to_cls(root_outcome) {
                if consider(cls) {
                    return best;
                }
            }
        }
    }
    best
}

/// Fast pre-filter for filenames that match the shared H16 sensitive-file list (`.env*`, `.envrc`,
/// private keys, keystores, service-account JSONs, and credential files).
/// `.env.example`/`.env.sample`/`.env.template` are excluded per Decision 13.
fn is_sensitive_filename(name: &str) -> bool {
    if is_env_example_file(name) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    lower == ".env"
        || lower.starts_with(".env.")
        || lower.ends_with(".env")
        || lower == ".envrc"
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.ends_with(".jks")
        || lower.ends_with(".keystore")
        || lower.ends_with(".kdbx")
        || lower.ends_with(".secret")
        || lower.starts_with("id_rsa")
        || lower.starts_with("id_ed25519")
        || lower.starts_with("id_ecdsa")
        || lower.starts_with("id_dsa")
        || (lower.starts_with("service-account") && lower.ends_with(".json"))
        || matches!(
            lower.as_str(),
            ".netrc"
                | ".npmrc"
                | ".pypirc"
                | ".pgpass"
                | ".htpasswd"
                | ".git-credentials"
                | "credentials"
                | "credentials.json"
                | "credentials.toml"
                | "secrets.yml"
                | "secrets.yaml"
                | "secrets.json"
                | "master.key"
                | "kubeconfig"
                | "hosts.yml"
        )
}

/// Shared H16 sensitive-path predicate used uniformly by direct reads (`classify_read_single`),
/// recursive search/archive walks, `git show <rev>:path`, and git-index checks.
fn is_sensitive_file_path(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if is_env_example_file(name) {
            return false;
        }
        if is_sensitive_filename(name) {
            return true;
        }
    }
    let comps: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    if comps.is_empty() {
        return false;
    }
    for (idx, comp) in comps.iter().enumerate() {
        let next = comps.get(idx + 1).map(String::as_str);
        match comp.as_str() {
            ".ssh" | ".aws" | ".gnupg" | ".password-store" | ".azure" => return true,
            ".docker" if next.is_some_and(|n| n == "config.json" || n == "*") => return true,
            ".kube" if next.is_some_and(|n| n == "config" || n == "*") => return true,
            ".config" if next == Some("gcloud") => return true,
            ".config"
                if next == Some("gh")
                    && comps.get(idx + 2).map(String::as_str) == Some("hosts.yml") =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Returns true if a `.gitignore` / `.git/info/exclude` file may contain a `!` negation rule
/// capable of un-ignoring hidden dotfiles in ripgrep (e.g. `!.env`, `!*`), or fails to read /
/// exceeds `MAX_GIT_CONFIG_BYTES` (fail closed). Benign template negations like `!.env.example`
/// and `!.gitkeep` are allowed.
fn gitignore_may_unignore_dotfile(path: &Path) -> bool {
    let meta = match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
        Ok(m) => m,
    };
    if !meta.is_file() || meta.len() > MAX_GIT_CONFIG_BYTES {
        return true;
    }
    let Ok(content) = std::fs::read_to_string(path) else {
        return true;
    };
    for line in content.lines() {
        let t = line.trim();
        if let Some(neg) = t.strip_prefix('!') {
            let neg_lower = neg.trim().to_ascii_lowercase();
            let benign = matches!(
                neg_lower.as_str(),
                ".env.example"
                    | ".env.sample"
                    | ".env.template"
                    | "**/.env.example"
                    | "**/.env.sample"
                    | "**/.env.template"
                    | ".gitkeep"
                    | "**/.gitkeep"
            );
            if !benign {
                return true;
            }
        }
    }
    false
}

/// Walks a single directory tree without honouring `.gitignore` and without skipping
/// `node_modules`, `.git`, or `target` (except when `skip_dotfiles` is true for default `rg`
/// invocations with no `--hidden`/`-.`/`-u`/`-g` flags and no `.rgignore`/`.ignore` or
/// negating `.gitignore` files).
/// Cached per `(root, follow_links, skip_dotfiles)` in `PathEvalState` and bounded by
/// `ctx.tree_walk_entry_cap` (500k) and `MAX_WALK_DURATION_MS` (150ms).
fn walk_single_root_for_sensitive_files(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    root_raw: &Path,
    root_key: PathBuf,
    follow_links: bool,
    skip_dotfiles: bool,
    resolver: &dyn LevelResolver,
) -> TreeWalkOutcome {
    if skip_dotfiles {
        // Check ancestor directories up to `run_root` for `.rgignore`, `.ignore`, or a `.gitignore`
        // (and `.git/info/exclude`) with `!` negations that can un-ignore hidden files like `!.env`.
        let mut cur = Some(root_raw);
        let run_root_norm = ctx.run_root.as_deref().map(normalize_path);
        while let Some(dir) = cur {
            if dir.join(".rgignore").exists()
                || dir.join(".ignore").exists()
                || gitignore_may_unignore_dotfile(&dir.join(".gitignore"))
                || gitignore_may_unignore_dotfile(&dir.join(".git/info/exclude"))
            {
                return walk_single_root_for_sensitive_files(
                    matrix,
                    ctx,
                    root_raw,
                    root_key,
                    follow_links,
                    false,
                    resolver,
                );
            }
            if run_root_norm
                .as_deref()
                .is_some_and(|rr| normalize_path(dir) == rr)
            {
                break;
            }
            cur = dir.parent();
        }
    }

    if let Some(cached) = ctx.eval_state.lock().ok().and_then(|s| {
        s.tree_walk_cache
            .get(&(root_key.clone(), follow_links, skip_dotfiles))
            .copied()
    }) {
        return cached;
    }

    let entry_cap = ctx.tree_walk_entry_cap;
    let (prior_entries, walk_started) = ctx
        .eval_state
        .lock()
        .ok()
        .map(|mut s| {
            let started = *s.walk_started.get_or_insert_with(std::time::Instant::now);
            (s.total_tree_walk_entries, started)
        })
        .unwrap_or_else(|| (0, std::time::Instant::now()));

    if prior_entries >= entry_cap || walk_started.elapsed().as_millis() >= MAX_WALK_DURATION_MS {
        if let Ok(mut s) = ctx.eval_state.lock() {
            s.tree_walk_cache.insert(
                (root_key, follow_links, skip_dotfiles),
                TreeWalkOutcome::OverBudget,
            );
        }
        return TreeWalkOutcome::OverBudget;
    }

    let mut queue: VecDeque<PathBuf> = VecDeque::new();
    let mut visited_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut local_entries: usize = 0;
    let mut outcome = TreeWalkOutcome::Clean;
    let mut saw_rg_ignore_override = false;
    visited_dirs.insert(root_key.clone());
    queue.push_back(root_raw.to_path_buf());

    'bfs: while let Some(dir) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            local_entries += 1;
            let over_count = prior_entries.saturating_add(local_entries) > entry_cap;
            let timed_out = (local_entries & 255) == 0
                && walk_started.elapsed().as_millis() >= MAX_WALK_DURATION_MS;
            if over_count || timed_out {
                outcome = TreeWalkOutcome::OverBudget;
                break 'bfs;
            }
            let ep = entry.path();
            if skip_dotfiles {
                if let Some(fname) = ep.file_name().and_then(|s| s.to_str()) {
                    if fname == ".rgignore"
                        || fname == ".ignore"
                        || (fname == ".gitignore" && gitignore_may_unignore_dotfile(&ep))
                    {
                        saw_rg_ignore_override = true;
                        break 'bfs;
                    }
                    if fname.starts_with('.') {
                        continue;
                    }
                }
            }
            if is_sensitive_file_path(&ep) {
                outcome = TreeWalkOutcome::SensitiveFound;
                break 'bfs;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if visited_dirs.insert(ep.clone()) {
                    queue.push_back(ep);
                }
                continue;
            }
            if ft.is_symlink() {
                // Check if the symlink points to a sensitive file (e.g., `n.txt -> .env` or `~/.ssh/id_rsa`).
                let ep_s = ep.to_string_lossy().into_owned();
                let er = ResolvedPath {
                    path: normalize_path(&ep),
                    raw_joined: ep.clone(),
                    unplaceable: false,
                    expanded_raw: ep_s.clone(),
                };
                let cls = classify_read_single(matrix, ctx, &ep_s, &er, resolver);
                if cls.level >= ALWAYS_HUMAN {
                    outcome = TreeWalkOutcome::SensitiveFound;
                    break 'bfs;
                }
                if follow_links {
                    if let Some(canon) = ctx.cached_canonicalize(&ep) {
                        if canon.is_dir() && visited_dirs.insert(canon.clone()) {
                            queue.push_back(canon);
                        }
                    }
                }
            }
        }
    }

    if let Ok(mut s) = ctx.eval_state.lock() {
        s.total_tree_walk_entries = s.total_tree_walk_entries.saturating_add(local_entries);
    }
    if saw_rg_ignore_override {
        // An inner `.rgignore` / `.ignore` could un-ignore `.env`; fall back to a full walk.
        let full = walk_single_root_for_sensitive_files(
            matrix,
            ctx,
            root_raw,
            root_key.clone(),
            follow_links,
            false,
            resolver,
        );
        if let Ok(mut s) = ctx.eval_state.lock() {
            s.tree_walk_cache
                .insert((root_key, follow_links, skip_dotfiles), full);
        }
        return full;
    }
    if let Ok(mut s) = ctx.eval_state.lock() {
        s.tree_walk_cache
            .insert((root_key, follow_links, skip_dotfiles), outcome);
    }
    outcome
}

/// Extracts path operands for `git grep` (skipping flags and the pattern operand).
fn extract_git_grep_paths(argv: &[String]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut after_dd = false;
    let mut skip_next = false;
    let mut needs_pattern = true;
    for arg in argv.iter().skip(2) {
        if skip_next {
            skip_next = false;
            continue;
        }
        if !after_dd && arg == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd && arg.starts_with('-') {
            if matches!(arg.as_str(), "-e" | "-f" | "--regexp" | "--file") {
                needs_pattern = false;
                skip_next = true;
                continue;
            }
            if arg.starts_with("--regexp=")
                || arg.starts_with("--file=")
                || (arg.starts_with("-e") && arg.len() > 2)
                || (arg.starts_with("-f") && arg.len() > 2)
            {
                needs_pattern = false;
                continue;
            }
            if matches!(
                arg.as_str(),
                "-A" | "-B" | "-C" | "-m" | "--max-count" | "--max-depth" | "--threads" | "-O"
            ) {
                skip_next = true;
            }
            continue;
        }
        if !after_dd && needs_pattern {
            needs_pattern = false;
            continue;
        }
        paths.push(arg.clone());
    }
    paths
}

/// Structural rule H10 + H14 + H15 + M5 + M6 + M7: bounded walk over recursive search commands
/// (`grep -r`/`-R`/`-d recurse`/`--directories=recurse`, ANY `rg`, `ag`, `ack`, `git grep`,
/// `git diff --no-index <dir>`, `diff -r`) and recursive archive/copy commands (`tar -c`, `zip`,
/// `cp -r`/`-R`, `rsync -r/-a`). Ignores all exclude/include/glob/ignore filters and does not skip
/// `node_modules`, `.git`, or `target`:
/// - M6: reachable secret file in a recursive search -> 85 (`shell.run`); in an archive/copy or
///   direct `$HOME`/`/` search -> 101 (`fs.read.secrets`)
/// - walk over budget -> `shell.run` (85)
/// - clean within budget -> `None` (keeps command's normal level).
fn walk_recursive_search_targets(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    cmd0: &str,
    argv: &[String],
    elevated: bool,
    resolver: &dyn LevelResolver,
) -> Option<Classification> {
    let mut follow_links = false;
    let mut is_search_cmd = false;
    let mut operands: Vec<String>;

    match cmd0 {
        "grep" | "egrep" | "fgrep" => {
            is_search_cmd = true;
            let mut recursive = false;
            let mut i = 1usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if a == "--" {
                    break;
                }
                if a == "--recursive" || (!a.starts_with("--") && short_flag_contains(a, 'r')) {
                    recursive = true;
                }
                if a == "--dereference-recursive"
                    || (!a.starts_with("--") && short_flag_contains(a, 'R'))
                {
                    recursive = true;
                    follow_links = true;
                }
                if !a.starts_with("--") && short_flag_contains(a, 'S') {
                    follow_links = true;
                }
                if a == "-d" || a == "--directories" {
                    if argv.get(i + 1).map(String::as_str) == Some("recurse") {
                        recursive = true;
                    }
                    i += 2;
                    continue;
                }
                if a == "-drecurse" || a == "--directories=recurse" {
                    recursive = true;
                }
                i += 1;
            }
            if !recursive {
                return None;
            }
            operands = extract_read_command_paths("grep", argv);
            if operands.is_empty() {
                operands.push(".".to_owned());
            }
        }
        "rg" => {
            is_search_cmd = true;
            follow_links = argv
                .iter()
                .skip(1)
                .take_while(|a| a.as_str() != "--")
                .any(|a| a == "--follow" || (!a.starts_with("--") && short_flag_contains(a, 'L')));
            operands = extract_read_command_paths("rg", argv);
            if operands.is_empty() {
                operands.push(".".to_owned());
            }
        }
        "ag" | "ack" => {
            is_search_cmd = true;
            follow_links = argv
                .iter()
                .skip(1)
                .take_while(|a| a.as_str() != "--")
                .any(|a| a == "--follow" || (!a.starts_with("--") && short_flag_contains(a, 'f')));
            let mut pos = Vec::new();
            let mut after_dd = false;
            for a in argv.iter().skip(1) {
                if !after_dd && a == "--" {
                    after_dd = true;
                    continue;
                }
                if !after_dd && a.starts_with('-') {
                    continue;
                }
                pos.push(a.clone());
            }
            operands = if pos.len() > 1 {
                pos[1..].to_vec()
            } else {
                vec![".".to_owned()]
            };
        }
        "git" if argv.get(1).map(String::as_str) == Some("grep") => {
            is_search_cmd = true;
            let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
            let raw_ops = extract_git_grep_paths(argv);
            // Keep any operand that resolves to an existing directory; if none (e.g. bare `git grep KEY`
            // or `git grep KEY HEAD~1`), walk `.` so secrets in the workspace are still checked.
            let existing_dirs: Vec<String> = raw_ops
                .into_iter()
                .filter(|op| {
                    resolve_logical_paths_ctx(op, cwd, ctx).iter().any(|r| {
                        !r.unplaceable && std::fs::metadata(&r.raw_joined).is_ok_and(|m| m.is_dir())
                    })
                })
                .collect();
            operands = if existing_dirs.is_empty() {
                vec![".".to_owned()]
            } else {
                existing_dirs
            };
        }
        // H14 + H26 + H28: `git diff --no-index <a> <b>` (explicit or implicit when 2 operands
        // include a path outside / climbing above the repo work tree) prints full file contents of
        // directory operands recursively (including dotfiles) -> 101 when a secret is present.
        "git" if git_diff_is_effective_no_index(argv, ctx) => {
            let operands_raw = extract_git_diff_operands(argv);
            operands = operands_raw.into_iter().map(str::to_owned).collect();
            if operands.is_empty() {
                return None;
            }
        }
        "tar" | "bsdtar" | "gtar" if is_tar_create(cmd0, argv) => {
            follow_links = argv
                .iter()
                .skip(1)
                .take_while(|a| a.as_str() != "--")
                .any(|a| {
                    matches!(a.as_str(), "-h" | "-L" | "--dereference")
                        || (!a.starts_with("--")
                            && (short_flag_contains(a, 'h') || short_flag_contains(a, 'L')))
                });
            operands = extract_copy_move_archive_sources(cmd0, argv);
            if operands.is_empty() {
                return None;
            }
        }
        "zip" => {
            let no_deref = argv
                .iter()
                .skip(1)
                .take_while(|a| a.as_str() != "--")
                .any(|a| {
                    a == "--symlinks" || (!a.starts_with("--") && short_flag_contains(a, 'y'))
                });
            follow_links = !no_deref;
            operands = parse_zip_output_and_sources(argv).1;
            if operands.is_empty() {
                return None;
            }
        }
        "cp" => {
            // H15: On macOS/BSD, `-r` (and `-R` without `-P`/`-a`) follows symlinks.
            let mut recursive = false;
            let mut cp_follows = false;
            for a in argv.iter().skip(1).take_while(|a| a.as_str() != "--") {
                if a == "--recursive" {
                    recursive = true;
                    cp_follows = true;
                } else if a == "--archive" || a == "--no-dereference" {
                    if a == "--archive" {
                        recursive = true;
                    }
                    cp_follows = false;
                } else if a == "--dereference" {
                    cp_follows = true;
                } else if a.starts_with('-') && !a.starts_with("--") {
                    for ch in a.chars().skip(1) {
                        match ch {
                            'r' | 'R' => {
                                recursive = true;
                                cp_follows = true;
                            }
                            'L' | 'H' => cp_follows = true,
                            'P' => cp_follows = false,
                            'a' => {
                                recursive = true;
                                cp_follows = false;
                            }
                            _ => {}
                        }
                    }
                }
            }
            if !recursive {
                return None;
            }
            follow_links = cp_follows;
            operands = extract_copy_move_archive_sources("cp", argv);
            if operands.is_empty() {
                return None;
            }
        }
        "rsync" => {
            let recursive = argv
                .iter()
                .skip(1)
                .take_while(|a| a.as_str() != "--")
                .any(|a| {
                    matches!(a.as_str(), "--recursive" | "--archive")
                        || (!a.starts_with("--")
                            && (short_flag_contains(a, 'r') || short_flag_contains(a, 'a')))
                });
            if !recursive {
                return None;
            }
            follow_links = argv
                .iter()
                .skip(1)
                .take_while(|a| a.as_str() != "--")
                .any(|a| {
                    matches!(
                        a.as_str(),
                        "--copy-links"
                            | "--copy-unsafe-links"
                            | "--copy-dirlinks"
                            | "--keep-dirlinks"
                    ) || (!a.starts_with("--")
                        && (short_flag_contains(a, 'L')
                            || short_flag_contains(a, 'k')
                            || short_flag_contains(a, 'K')))
                });
            operands = extract_copy_move_archive_sources("rsync", argv);
            if operands.is_empty() {
                return None;
            }
        }
        "diff" => {
            is_search_cmd = true;
            let recursive = argv
                .iter()
                .skip(1)
                .take_while(|a| a.as_str() != "--")
                .any(|a| {
                    a == "--recursive" || (!a.starts_with("--") && short_flag_contains(a, 'r'))
                });
            if !recursive {
                return None;
            }
            let mut pos = Vec::new();
            let mut after_dd = false;
            for a in argv.iter().skip(1) {
                if !after_dd && a == "--" {
                    after_dd = true;
                    continue;
                }
                if !after_dd && a.starts_with('-') {
                    continue;
                }
                pos.push(a.clone());
            }
            operands = pos;
            if operands.is_empty() {
                return None;
            }
        }
        _ => return None,
    }

    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    let home_norm = ctx.home_dir.as_deref().map(normalize_path);
    let rg_inspects_hidden = cmd0 != "rg"
        || std::env::var_os("RIPGREP_CONFIG_PATH").is_some_and(|v| !v.is_empty())
        || argv
            .iter()
            .skip(1)
            .take_while(|a| a.as_str() != "--")
            .any(|a| {
                matches!(
                    a.as_str(),
                    "--hidden"
                        | "--no-ignore"
                        | "--no-ignore-dot"
                        | "--no-ignore-vcs"
                        | "--no-ignore-files"
                        | "--no-ignore-global"
                        | "--no-ignore-parent"
                        | "--no-ignore-exclude"
                        | "--unrestricted"
                        | "-g"
                        | "--glob"
                        | "--iglob"
                        | "--glob-case-insensitive"
                        | "--ignore-file"
                ) || a.starts_with("--glob=")
                    || a.starts_with("--iglob=")
                    || a.starts_with("--ignore-file=")
                    || (a.starts_with("-g") && a.len() > 2)
                    || (!a.starts_with("--")
                        && a.len() > 1
                        && a.starts_with('-')
                        // `-.` is rg's short `--hidden`, in any short-flag group.
                        && (a.contains('.')
                            || short_flag_contains(a, 'u')
                            || short_flag_contains(a, 'g')))
            });
    let skip_dotfiles = cmd0 == "rg" && !rg_inspects_hidden;
    let mut saw_over_budget = false;
    let mut saw_search_sensitive = false;
    let mut seen_roots: BTreeSet<PathBuf> = BTreeSet::new();

    for op in &operands {
        for r in resolve_logical_paths_ctx(op, cwd, ctx) {
            if r.unplaceable {
                continue;
            }
            // LOW: Searching hidden files in `$HOME` (`rg --hidden foo ~`, `grep -r foo ~`) or
            // archiving `$HOME` / `/` directly reaches `~/.ssh`, `~/.aws`, etc. -> `fs.read.secrets` (101)
            // without crawling outside on disk. Plain `rg --files ~` stays `fs.read.outside` (90).
            if rg_inspects_hidden
                && (r.path == Path::new("/") || home_norm.as_deref().is_some_and(|h| r.path == h))
            {
                if let Some(act) = matrix.action_by_id("fs.read.secrets") {
                    return Some(build_classification(
                        matrix,
                        act,
                        resolver,
                        MatchedBy::Rule,
                        0,
                        1,
                        elevated,
                        false,
                    ));
                }
            }
            // M7: Walk every root whose scope isn't `outside` (covers both `run` and `project` roots).
            if !matches!(infer_path_scope(&r, ctx), Some("run" | "project")) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&r.raw_joined) else {
                continue;
            };
            if !meta.is_dir() {
                continue;
            }
            let root_key = ctx
                .cached_canonicalize(&r.raw_joined)
                .unwrap_or_else(|| r.path.clone());
            if !seen_roots.insert(root_key.clone()) {
                continue;
            }
            match walk_single_root_for_sensitive_files(
                matrix,
                ctx,
                &r.raw_joined,
                root_key,
                follow_links,
                skip_dotfiles,
                resolver,
            ) {
                TreeWalkOutcome::SensitiveFound => {
                    if is_search_cmd {
                        // M6: Reachable sensitive file in a recursive search -> 85 (asks by default,
                        // overridable by dial; direct `cat .env` stays 101).
                        saw_search_sensitive = true;
                    } else if let Some(act) = matrix.action_by_id("fs.read.secrets") {
                        return Some(build_classification(
                            matrix,
                            act,
                            resolver,
                            MatchedBy::Rule,
                            0,
                            1,
                            elevated,
                            false,
                        ));
                    }
                }
                TreeWalkOutcome::OverBudget => {
                    saw_over_budget = true;
                }
                TreeWalkOutcome::Clean => {}
            }
        }
    }

    if saw_search_sensitive || saw_over_budget {
        return Some(bash_fallback(matrix, ctx, resolver, elevated, true, 0, 1));
    }
    None
}

/// Shell-single-quotes a slice of argv tokens so they round-trip losslessly into `classify_bash_depth`.
fn shell_quote_argv(tokens: &[String]) -> String {
    tokens
        .iter()
        .map(|t| {
            if t.is_empty() {
                "''".to_owned()
            } else {
                format!("'{}'", t.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Extracts inner command argvs from `find` `-exec` / `-execdir` / `-ok` / `-okdir` predicates.
/// Substitutes `{}` placeholders with the first `find` start path (or `.`) so path scope is preserved.
fn extract_find_exec_commands(argv: &[String]) -> Vec<Vec<String>> {
    let start_paths = extract_find_start_paths(argv);
    let placeholder = start_paths.first().map(String::as_str).unwrap_or(".");
    let mut cmds = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        if matches!(argv[i].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            i += 1;
            let mut inner = Vec::new();
            while i < argv.len() && !matches!(argv[i].as_str(), ";" | "+") {
                let tok = if argv[i].contains("{}") {
                    argv[i].replace("{}", placeholder)
                } else {
                    argv[i].clone()
                };
                inner.push(tok);
                i += 1;
            }
            if !inner.is_empty() {
                cmds.push(inner);
            }
            if i < argv.len() {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    cmds
}

/// Extracts file write targets from `find` `-fprint` / `-fprint0` / `-fprintf` / `-fls` predicates.
fn extract_find_write_targets(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        match argv[i].as_str() {
            "-fprint" | "-fprint0" | "-fls" => {
                if let Some(target) = argv.get(i + 1) {
                    if target != "/dev/null" {
                        out.push(target.clone());
                    }
                }
                i += 2;
            }
            "-fprintf" => {
                if let Some(target) = argv.get(i + 1) {
                    if target != "/dev/null" {
                        out.push(target.clone());
                    }
                }
                i += 3;
            }
            _ => i += 1,
        }
    }
    out
}

struct SedInspection {
    write_targets: Vec<String>,
    read_targets: Vec<String>,
    /// True if any script command/syntax is NOT on the strict read-only allowlist (floors at >= 85).
    is_opaque: bool,
}

/// Structural rule A4 + B5: allowlist parser for `sed` scripts.
/// Read-only allowlist: `p P = l q Q d D n N g G h H x b t T : #`, `{`/`}` blocks, `y///`, and
/// `s///` with flags restricted to `[gpiIMm0-9]`. Parses `/re/`, `\cREc`, `first~step`, `0,/re/`,
/// `,+N`, `$`, `!` addresses. Anything outside the allowlist (`w W r R e F v z`, `-f`, unknown,
/// unbalanced `{}`) sets `is_opaque = true` and extracts `w`/`W`/`s///w` write targets and `r`/`R`
/// read targets so writes/reads escalate to 90/101.
fn inspect_sed_scripts(argv: &[String]) -> SedInspection {
    let mut scripts = Vec::new();
    let mut after_dd = false;
    let mut has_explicit_script = false;
    let mut positional = Vec::new();
    let mut has_uninspectable_script_file = false;
    let mut i = 1usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if !after_dd && arg == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && arg.starts_with('-') && arg != "-" {
            if matches!(arg, "-e" | "--expression") {
                has_explicit_script = true;
                if let Some(s) = argv.get(i + 1) {
                    scripts.push(s.as_str());
                }
                i += 2;
                continue;
            }
            if let Some(s) = arg.strip_prefix("--expression=") {
                has_explicit_script = true;
                scripts.push(s);
                i += 1;
                continue;
            }
            if !arg.starts_with("--") {
                if let Some(idx) = arg[1..].find('e') {
                    has_explicit_script = true;
                    let after_e = &arg[2 + idx..];
                    if !after_e.is_empty() {
                        scripts.push(after_e);
                        i += 1;
                    } else {
                        if let Some(s) = argv.get(i + 1) {
                            scripts.push(s.as_str());
                        }
                        i += 2;
                    }
                    continue;
                }
            }
            if matches!(arg, "-f" | "--file")
                || (!arg.starts_with("--") && short_flag_contains(arg, 'f'))
            {
                has_explicit_script = true;
                has_uninspectable_script_file = true;
                i += 2;
                continue;
            }
            if arg.starts_with("--file=") {
                has_explicit_script = true;
                has_uninspectable_script_file = true;
                i += 1;
                continue;
            }
            if (arg == "-i"
                || (!arg.starts_with("--")
                    && arg.ends_with('i')
                    && arg[1..].bytes().all(|b| b.is_ascii_alphabetic())))
                && argv.get(i + 1).is_some_and(|next| next.is_empty())
            {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        positional.push(arg);
        i += 1;
    }
    if !has_explicit_script {
        if let Some(first) = positional.first() {
            scripts.push(first);
        }
    }

    let mut write_targets = Vec::new();
    let mut read_targets = Vec::new();
    let mut is_opaque = has_uninspectable_script_file || scripts.is_empty();
    for script in scripts {
        if !parse_sed_script_allowlist(script, &mut write_targets, &mut read_targets) {
            is_opaque = true;
        }
    }
    SedInspection {
        write_targets,
        read_targets,
        is_opaque,
    }
}

/// Parses one `sed` script strictly against the read-only allowlist. Returns `true` ONLY if every
/// command in the script is allowlisted; always extracts any `w`/`W`/`s///w` write targets and
/// `r`/`R` read targets even inside `{ ... }` blocks or after arbitrary addresses.
fn parse_sed_script_allowlist(
    script: &str,
    write_targets: &mut Vec<String>,
    read_targets: &mut Vec<String>,
) -> bool {
    let bytes = script.as_bytes();
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    let mut all_allowed = true;

    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n' | b';') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'}' {
            if brace_depth == 0 {
                all_allowed = false;
            } else {
                brace_depth -= 1;
            }
            i += 1;
            continue;
        }

        // Parse 0, 1, or 2 addresses (`N`, `N~M`, `$`, `/re/`, `\cREc`, `,+N`, `,~N`) + optional `!`.
        i = skip_sed_addresses(script, i);
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let cmd = bytes[i];
        i += 1;
        match cmd {
            b'{' => {
                brace_depth += 1;
            }
            b'}' => {
                if brace_depth == 0 {
                    all_allowed = false;
                } else {
                    brace_depth -= 1;
                }
            }
            b'p' | b'P' | b'=' | b'l' | b'd' | b'D' | b'n' | b'N' | b'g' | b'G' | b'h' | b'H'
            | b'x' => {
                while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                    i += 1;
                }
                if i < bytes.len() && !matches!(bytes[i], b';' | b'\n' | b'\r' | b'}' | b'#') {
                    all_allowed = false;
                    while i < bytes.len() && !matches!(bytes[i], b';' | b'\n' | b'}') {
                        i += 1;
                    }
                }
            }
            b'q' | b'Q' => {
                while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                    i += 1;
                }
                // Optional numeric exit status.
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                    i += 1;
                }
                if i < bytes.len() && !matches!(bytes[i], b';' | b'\n' | b'\r' | b'}' | b'#') {
                    all_allowed = false;
                    while i < bytes.len() && !matches!(bytes[i], b';' | b'\n' | b'}') {
                        i += 1;
                    }
                }
            }
            b'b' | b't' | b'T' | b':' => {
                // Label name up to `;`, `\n`, `}`, `#`, or EOF.
                while i < bytes.len() && !matches!(bytes[i], b';' | b'\n' | b'\r' | b'}' | b'#') {
                    i += 1;
                }
            }
            b's' => {
                // `s<delim><pat><delim><repl><delim><flags>`
                if i >= bytes.len() || matches!(bytes[i], b'\n' | b'\\') {
                    return false;
                }
                let delim = bytes[i];
                i += 1;
                let Some(next) = skip_sed_delimited(bytes, i, delim, true) else {
                    return false;
                };
                let Some(after_repl) = skip_sed_delimited(bytes, next, delim, false) else {
                    return false;
                };
                i = after_repl;
                // Scan flags up to `;`, `\n`, `}`, `#`, or EOF.
                while i < bytes.len() && !matches!(bytes[i], b';' | b'\n' | b'\r' | b'}' | b'#') {
                    let f = bytes[i];
                    if f == b'w' || f == b'W' {
                        all_allowed = false;
                        i += 1;
                        let target_start = i;
                        while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r' | b'}') {
                            i += 1;
                        }
                        let target = script[target_start..i].trim();
                        if !target.is_empty() && target != "/dev/null" {
                            write_targets.push(target.to_owned());
                        }
                        break;
                    }
                    if !matches!(
                        f,
                        b'g' | b'p' | b'i' | b'I' | b'M' | b'm' | b'0'..=b'9' | b' ' | b'\t'
                    ) {
                        all_allowed = false;
                    }
                    i += 1;
                }
            }
            b'y' => {
                if i >= bytes.len() || matches!(bytes[i], b'\n' | b'\\') {
                    return false;
                }
                let delim = bytes[i];
                i += 1;
                let Some(next) = skip_sed_delimited(bytes, i, delim, false) else {
                    return false;
                };
                let Some(after_dst) = skip_sed_delimited(bytes, next, delim, false) else {
                    return false;
                };
                i = after_dst;
            }
            b'w' | b'W' => {
                // `w <file>`, `w<file>` (no space!), `W <file>` -> write target + NOT read-only!
                all_allowed = false;
                let target_start = i;
                while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r' | b'}') {
                    i += 1;
                }
                let target = script[target_start..i].trim();
                if !target.is_empty() && target != "/dev/null" {
                    write_targets.push(target.to_owned());
                }
            }
            b'r' | b'R' => {
                // `r <file>`, `r<file>`, `R <file>` -> read target + NOT read-only!
                all_allowed = false;
                let target_start = i;
                while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r' | b'}') {
                    i += 1;
                }
                let target = script[target_start..i].trim();
                if !target.is_empty() && target != "/dev/null" {
                    read_targets.push(target.to_owned());
                }
            }
            _ => {
                // `e`, `F`, `v`, `z`, `a`, `i`, `c`, or unknown command -> NOT read-only!
                all_allowed = false;
                while i < bytes.len() && !matches!(bytes[i], b'\n' | b';' | b'}') {
                    i += 1;
                }
            }
        }
    }
    all_allowed && brace_depth == 0
}

fn skip_sed_delimited(
    bytes: &[u8],
    mut i: usize,
    delim: u8,
    handle_char_class: bool,
) -> Option<usize> {
    let mut in_class = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_class {
            // Structural rule C1 / H7: inside POSIX/BSD/GNU sed `[...]`, `\` is literal (NEVER an
            // escape). Handle POSIX nested `[:cls:]`, `[.x.]`, and `[=x=]`.
            if b == b'[' && matches!(bytes.get(i + 1), Some(b':' | b'.' | b'=')) {
                let tag = bytes[i + 1];
                let mut j = i + 2;
                while j + 1 < bytes.len() && !(bytes[j] == tag && bytes[j + 1] == b']') {
                    j += 1;
                }
                if j + 1 < bytes.len() {
                    i = j + 2;
                    continue;
                }
            }
            if b == b']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if handle_char_class && b == b'[' {
            in_class = true;
            i += 1;
            if bytes.get(i) == Some(&b'^') {
                i += 1;
            }
            if bytes.get(i) == Some(&b']') {
                i += 1;
            }
            continue;
        }
        if b == delim {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn skip_one_sed_address(bytes: &[u8], mut i: usize) -> Option<usize> {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    match bytes[i] {
        b'/' => skip_sed_delimited(bytes, i + 1, b'/', true),
        b'\\' => {
            // Alternate regex address `\cREc` (e.g. `\%x%`).
            let delim = *bytes.get(i + 1)?;
            if delim == b'\n' {
                return None;
            }
            skip_sed_delimited(bytes, i + 2, delim, true)
        }
        b'$' => Some(i + 1),
        b'+' | b'~' if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) => {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            Some(i)
        }
        b'0'..=b'9' => {
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            // GNU step address `first~step` (e.g. `1~2`).
            if bytes.get(i) == Some(&b'~') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            Some(i)
        }
        _ => None,
    }
}

fn skip_sed_addresses(script: &str, mut i: usize) -> usize {
    let bytes = script.as_bytes();
    if let Some(after_first) = skip_one_sed_address(bytes, i) {
        i = after_first;
        // Skip optional regex address flags `I`/`M` after `/re/` or `\cREc`.
        while i < bytes.len() && matches!(bytes[i], b'I' | b'M') {
            i += 1;
        }
        let mut probe = i;
        while probe < bytes.len() && matches!(bytes[probe], b' ' | b'\t') {
            probe += 1;
        }
        if bytes.get(probe) == Some(&b',') {
            if let Some(after_second) = skip_one_sed_address(bytes, probe + 1) {
                i = after_second;
                while i < bytes.len() && matches!(bytes[i], b'I' | b'M') {
                    i += 1;
                }
            }
        }
    }
    loop {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if bytes.get(i) == Some(&b'!') {
            i += 1;
        } else {
            break;
        }
    }
    i
}

/// Inspects `awk` program text for output redirections (`> "file"` / `>> "file"`) and
/// dangerous side-effect constructs (`system(`, `| "`, `getline <`).
fn inspect_awk_program(argv: &[String]) -> (Vec<String>, bool) {
    let mut after_dd = false;
    let mut has_prog_file = false;
    let mut program: Option<&str> = None;
    let mut i = 1usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if !after_dd && arg == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && arg.starts_with('-') {
            if matches!(arg, "-f" | "--file") {
                has_prog_file = true;
                i += 2;
                continue;
            }
            if arg.starts_with("--file=") {
                has_prog_file = true;
                i += 1;
                continue;
            }
            if matches!(arg, "-F" | "-v") {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if !has_prog_file && program.is_none() {
            program = Some(arg);
        }
        break;
    }

    let mut write_targets = Vec::new();
    let mut is_opaque_or_mutating = has_prog_file;
    if let Some(prog) = program {
        if prog.contains("system(")
            || prog.contains("system (")
            || prog.contains("| \"")
            || prog.contains("|\"")
        {
            is_opaque_or_mutating = true;
        }
        // Scan for `> "path"` or `>> "path"` literals inside the awk program.
        let bytes = prog.as_bytes();
        let mut j = 0usize;
        while j < bytes.len() {
            if bytes[j] == b'>' {
                let mut k = j + 1;
                if bytes.get(k) == Some(&b'>') {
                    k += 1;
                }
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if bytes.get(k) == Some(&b'"') {
                    let start = k + 1;
                    let mut end = start;
                    while end < bytes.len() && bytes[end] != b'"' {
                        if bytes[end] == b'\\' && end + 1 < bytes.len() {
                            end += 2;
                            continue;
                        }
                        end += 1;
                    }
                    let target = &prog[start..end];
                    if !target.is_empty() && target != "/dev/null" {
                        write_targets.push(target.to_owned());
                        is_opaque_or_mutating = true;
                    }
                    j = end.saturating_add(1);
                    continue;
                }
            }
            j += 1;
        }
    }
    (write_targets, is_opaque_or_mutating)
}

/// Returns true if `perl` is invoked with in-place editing (`-i`, `-i.bak`, `-pi`, `-pie`, etc.).
fn perl_is_in_place(argv: &[String]) -> bool {
    for arg in argv.iter().skip(1) {
        if arg == "--" {
            break;
        }
        if !arg.starts_with('-') || arg.starts_with("--") {
            continue;
        }
        if arg == "-i" || arg.starts_with("-i") || short_flag_contains(arg, 'i') {
            return true;
        }
    }
    false
}

/// Returns `true` when `cmd0` explicitly supports `--` with path-checked operands after `--`.
fn command_allows_double_dash_paths(cmd0: &str, argv: &[String]) -> bool {
    match cmd0 {
        "ls" | "cat" | "head" | "tail" | "wc" | "rg" | "grep" | "egrep" | "fgrep" | "sed"
        | "mkdir" | "touch" | "cp" | "mv" | "ln" | "rm" | "rmdir" | "unlink" | "tee" | "chmod"
        | "chown" | "chgrp" => true,
        "git" => argv.get(1).is_some_and(|sub| {
            matches!(
                sub.as_str(),
                "status"
                    | "diff"
                    | "log"
                    | "show"
                    | "shortlog"
                    | "blame"
                    | "rev-parse"
                    | "describe"
                    | "rev-list"
                    | "ls-files"
                    | "ls-tree"
                    | "merge-base"
                    | "cat-file"
                    | "range-diff"
                    | "diff-tree"
                    | "diff-files"
                    | "diff-index"
                    | "whatchanged"
                    | "grep"
                    | "add"
                    | "checkout"
                    | "reset"
                    | "restore"
                    | "clean"
                    | "cherry-pick"
                    | "merge"
                    | "rebase"
                    | "remote"
                    | "rm"
                    | "mv"
            )
        }),
        _ => false,
    }
}

/// Structural rule H2: returns `true` if any argument before `--` (on commands other than pure
/// output/no-op builtins `echo`/`true`/`false`/`:`) starts with an expanded variable (`$VAR`,
/// `$_`, `"$_"`) or with an unquoted glob (`*`, `?`) that expands on disk to any `-`-prefixed
/// filename (such as `--pre=sh`).
fn args_may_inject_option(
    cmd0: &str,
    argv: &[String],
    starts_with_var: &[bool],
    starts_with_glob: &[bool],
    ctx: &MatchContext,
) -> bool {
    if matches!(cmd0, "" | "echo" | "true" | "false" | ":") {
        return false;
    }
    let allow_dd = command_allows_double_dash_paths(cmd0, argv);
    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    for (idx, arg) in argv.iter().enumerate().skip(1) {
        if allow_dd && arg == "--" {
            break;
        }
        if starts_with_var.get(idx).copied().unwrap_or(false) {
            return true;
        }
        if starts_with_glob.get(idx).copied().unwrap_or(false) {
            let resolved = resolve_logical_path_for_ctx(arg, cwd, ctx);
            let expanded = expand_on_disk_glob(resolved, ctx);
            if ctx.is_path_budget_exceeded() {
                return true;
            }
            if expanded.iter().any(|r| {
                r.raw_joined
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with('-'))
            }) {
                return true;
            }
        }
    }
    false
}

fn classify_bash_segment(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    segment: &str,
    is_pipe_rhs: bool,
    defined_names: &BTreeSet<String>,
    resolver: &dyn LevelResolver,
    depth: usize,
) -> Classification {
    let parsed = parse_segment_redirects(segment);
    if parsed.cmd0_is_dynamic || ctx.is_path_budget_exceeded() {
        return unknown_classification(1);
    }
    let parsed_argv_len = parsed.argv.len();
    let parsed_starts_with_var = parsed.argv_starts_with_var;
    let parsed_starts_with_glob = parsed.argv_starts_with_glob;
    let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
    let arg_offset = parsed_argv_len.saturating_sub(stripped.argv.len());
    let stripped_starts_var = if arg_offset <= parsed_starts_with_var.len() {
        &parsed_starts_with_var[arg_offset..]
    } else {
        &[]
    };
    let stripped_starts_glob = if arg_offset <= parsed_starts_with_glob.len() {
        &parsed_starts_with_glob[arg_offset..]
    } else {
        &[]
    };

    let raw_argv0_full = stripped.argv.first().map(String::as_str).unwrap_or("");
    let raw_cmd0_pre = raw_argv0_full.rsplit(['/', '\\']).next().unwrap_or("");
    let shadowed_by_def = !raw_cmd0_pre.is_empty() && defined_names.contains(raw_cmd0_pre);
    let has_non_harmless_env = stripped
        .env_assignments
        .iter()
        .any(|(k, _)| !is_harmless_env_var(k));

    // A pure stdin-only read filter on the right-hand side of a pipe (`| sort -u`, `| uniq -c`)
    // touches no files and counts as `fs.read` (1) when there are no redirections, non-harmless
    // env prefixes, untrusted command paths, option-injecting expansions, or shadowed names.
    if is_pipe_rhs
        && parsed.output_targets.is_empty()
        && parsed.input_targets.is_empty()
        && parsed.here_string.is_none()
        && !stripped.elevated
        && !stripped.opaque
        && !shadowed_by_def
        && !has_non_harmless_env
        && is_trusted_command_path(raw_argv0_full)
        && stripped.extra_scripts.is_empty()
        && !args_may_inject_option(
            raw_cmd0_pre,
            &stripped.argv,
            stripped_starts_var,
            stripped_starts_glob,
            ctx,
        )
        && is_safe_stdin_pipeline_filter(&stripped.argv)
    {
        if let Some(act) = matrix.action_by_id("fs.read") {
            return build_classification(
                matrix,
                act,
                resolver,
                MatchedBy::Rule,
                0,
                1,
                false,
                false,
            );
        }
    }

    let mut best: Option<Classification> = None;
    let mut consider = |c: Classification| {
        if best.as_ref().is_none_or(|b| c.level > b.level) {
            best = Some(c);
        }
    };

    // Any command name defined earlier as a shell function or alias in this command is opaque (>= 85).
    if shadowed_by_def {
        consider(bash_fallback(
            matrix,
            ctx,
            resolver,
            stripped.elevated,
            true,
            0,
            1,
        ));
    }

    // Evaluate env variable prefixes (`VAR=val cmd`, `env VAR=val cmd`, `sudo VAR=val cmd`).
    if let Some(env_cls) = evaluate_env_assignments(
        matrix,
        ctx,
        &stripped.env_assignments,
        stripped.elevated,
        resolver,
        depth,
    ) {
        consider(env_cls);
    }

    // Classify any extra scripts extracted by wrappers (`env -S '...'`, `env --split-string=...`).
    for extra in &stripped.extra_scripts {
        consider(bash_fallback(
            matrix,
            ctx,
            resolver,
            stripped.elevated,
            true,
            0,
            1,
        ));
        let mut inner_cls = classify_bash_depth(matrix, ctx, extra, resolver, depth + 1);
        inner_cls.elevated |= stripped.elevated;
        inner_cls.opaque_wrapper = true;
        if inner_cls.elevated {
            inner_cls.traits.insert(ActionTrait::Elevated);
        }
        consider(inner_cls);
    }

    // Any input redirection reads its source file (`< ~/.aws/credentials`, `<> ~/.ssh/id_rsa`).
    // Checked before output redirections so `fs.read.secrets` (101) takes priority over
    // `fs.write.outside` (101) on `<>` read+write ties.
    for src in &parsed.input_targets {
        let read_cls = classify_read(matrix, ctx, src, resolver);
        if read_cls.level > 1 {
            let mut c = read_cls;
            c.elevated |= stripped.elevated;
            if c.elevated {
                c.traits.insert(ActionTrait::Elevated);
            }
            consider(c);
        }
    }

    // Any output redirection writes to its target file (`>`, `>>`, `>|`, `<>`, `1<>`, etc.).
    for target in &parsed.output_targets {
        let mut write_cls = classify_edit(matrix, ctx, target, resolver);
        if stripped.elevated {
            write_cls.elevated = true;
            write_cls.traits.insert(ActionTrait::Elevated);
        }
        consider(write_cls);
    }

    // `nohup <cmd>` carries at least `process.server` (45).
    if stripped.saw_nohup {
        if let Some(act) = matrix.action_by_id("process.server") {
            consider(build_classification(
                matrix,
                act,
                resolver,
                MatchedBy::Rule,
                0,
                1,
                stripped.elevated,
                stripped.opaque,
            ));
        }
    }

    // Confirmed test/lint/preview commands from MatchContext (exact match, or prefix match when
    // all extra flags pass the command's option allowlist, e.g. `cargo test --nocapture`).
    let mut is_confirmed_project_command = false;
    let mut exact_confirmed_project_cmd = false;
    if !stripped.argv.is_empty() {
        let exact_test = ctx
            .test_commands
            .iter()
            .any(|c| !c.is_empty() && c == &stripped.argv);
        let test_matched = exact_test
            || ctx.test_commands.iter().any(|c| {
                !c.is_empty()
                    && stripped.argv.starts_with(c)
                    && command_options_allowlisted(raw_cmd0_pre, &stripped.argv)
            });
        if test_matched {
            is_confirmed_project_command = true;
            exact_confirmed_project_cmd |= exact_test;
            if let Some(act) = matrix.action_by_id("test.run") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }
        let preview_matched = ctx.preview_commands.iter().any(|c| c == &stripped.argv);
        if preview_matched {
            is_confirmed_project_command = true;
            exact_confirmed_project_cmd = true;
            if let Some(act) = matrix.action_by_id("preview.run") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }
    }

    // Structural rule A2: command words containing `/` or `\` outside trusted system bin dirs
    // (`./ls`, `src/ls`, `/tmp/ls`, `bin/rg`, `./git`) floor at `shell.run` (85) unless they are
    // an explicitly confirmed project test/preview command.
    let untrusted_command_path = !raw_argv0_full.is_empty()
        && !is_trusted_command_path(raw_argv0_full)
        && !is_confirmed_project_command;
    if untrusted_command_path {
        consider(bash_fallback(
            matrix,
            ctx,
            resolver,
            stripped.elevated,
            true,
            0,
            1,
        ));
    }

    // Opaque wrapper (`sh -c`, `bash -ec`, `zsh -ec`, `ksh -c`, `fish -c`, `eval`, `xargs`,
    // `bash <<< ...`, `npx`, `docker exec`, `ssh`):
    // floor is at least the Bash fallback, plus anything higher matched inside the wrapped script.
    if stripped.opaque {
        let floor = bash_fallback(matrix, ctx, resolver, stripped.elevated, true, 0, 1);
        consider(floor);
        if let Some(ref script) = stripped.opaque_inner_script {
            let mut inner_cls = classify_bash_depth(matrix, ctx, script, resolver, depth + 1);
            inner_cls.elevated |= stripped.elevated;
            inner_cls.opaque_wrapper = true;
            if inner_cls.elevated {
                inner_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(inner_cls);
        }
    }

    let raw_cmd0 = stripped
        .argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
        .unwrap_or("");

    // Apply `env -C DIR` / `env --chdir DIR` override before git global option peeling and all
    // path resolution so `env -C ~ rm -rf Documents` / `env -C ~ sed -i 1d .zshrc` resolve in DIR.
    let env_chdir_ctx_owned = stripped.chdir_override.as_deref().map(|dir| {
        let mut c = ctx.clone();
        let base_cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
        let resolved_list = resolve_logical_paths_ctx(dir, base_cwd, ctx);
        let mut target_cwd = PathBuf::from("/__tamma_outside_unknown__");
        if resolved_list.len() == 1 && !resolved_list[0].unplaceable {
            target_cwd = resolved_list[0].path.clone();
        }
        c.cwd = Some(target_cwd);
        c
    });
    let base_eff_ctx = env_chdir_ctx_owned.as_ref().unwrap_or(ctx);

    // Peel `git` global options (`-c`, `-C`, `--no-pager`, `--git-dir`, etc.) before matching & facts.
    let (effective_argv, effective_ctx_owned, peeled_git) = if raw_cmd0 == "git" {
        let peeled = peel_git_global_options(&stripped.argv, base_eff_ctx);
        let ov_ctx = peeled.cwd_override.clone().map(|dir| {
            let mut c = base_eff_ctx.clone();
            c.cwd = Some(dir);
            c
        });
        let argv = peeled.argv.clone();
        (argv, ov_ctx, Some(peeled))
    } else {
        (stripped.argv.clone(), None, None)
    };
    let eff_ctx = effective_ctx_owned.as_ref().unwrap_or(base_eff_ctx);
    let inner_normalized = join_argv_with_basename(&effective_argv);
    let inner = inner_normalized.as_str();
    let argv = &effective_argv;
    let cmd0 = argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
        .unwrap_or("");

    // Structural rule A3 / B1: any option outside the command/subcommand's explicit allowlist
    // (or any command without a spec) floors rules below 85 at `shell.run` (85). Applied after
    // rule matching so rules already >= 85 (e.g. `net.request.send` 85) retain their action ID.
    let mut options_ok = exact_confirmed_project_cmd || command_options_allowlisted(cmd0, argv);

    // Structural rule H2: in argument position before `--`, any word starting with an expanded
    // `$VAR` (including `$_` and `"$_"`) or an unquoted `*`/`?` glob that matches a `-`-prefixed
    // filename on disk can inject an unlisted option -> floor at 85.
    if args_may_inject_option(
        raw_cmd0,
        &stripped.argv,
        stripped_starts_var,
        stripped_starts_glob,
        eff_ctx,
    ) {
        options_ok = false;
    }

    // Structural rule C2 (H8): `sed` `-i` / `--in-place` backup suffix containing `/` or `*`
    // can write backup files outside the project -> `fs.write.outside` (101).
    if cmd0 == "sed" && sed_has_dangerous_backup_suffix(argv) {
        if let Some(act) = matrix.action_by_id("fs.write.outside") {
            consider(build_classification(
                matrix,
                act,
                resolver,
                MatchedBy::Rule,
                0,
                1,
                stripped.elevated,
                true,
            ));
        }
    }

    // Structural rule H9 + H11 + L1 + L2 + LOW: `git push` may stay at `git.push` (60) only for a
    // plain configured remote name (`[A-Za-z0-9_-]+`, present as `[remote "<name>"]` in the run
    // repo's `.git/config` with network `url`/`pushurl` when `run_root` exists on disk, and with
    // no local `<name>`, `<name>.git`, or `<name>/.git` path in cwd), without `--repo`/
    // `--receive-pack`/`--exec`/`--mirror`/`--all`/`--tags`/`--follow-tags`/`-o`/`--push-option`,
    // `--recurse-submodules` other than `no`/`check`, or `*`/`..` refspecs. Local/file:// remotes
    // (direct or configured via `url`/`pushurl`/`insteadOf`) floor at 85 inside the project and
    // escalate to 101 outside the project.
    if cmd0 == "git" && argv.get(1).map(String::as_str) == Some("push") {
        let push = parse_git_push_args(argv);
        let remote_is_verified_configured = push
            .remote
            .is_some_and(|r| is_verified_configured_git_remote(r, eff_ctx));
        let remote_rejected =
            (push.remote.is_some() && !remote_is_verified_configured) || push.repo_opt.is_some();
        if push.has_disallowed_flag || remote_rejected {
            options_ok = false;
        }
        // L1: Check configured remote's `url`/`pushurl` (or all remotes for bare `git push`).
        if let Some(run_root) = eff_ctx.run_root.as_deref() {
            if run_root.exists() {
                if let Some(repo) = resolve_git_repo_for_dir(run_root, eff_ctx) {
                    let risk = evaluate_configured_remote_url_risk(
                        &repo,
                        push.remote,
                        true,
                        &stripped.env_assignments,
                        eff_ctx,
                    );
                    match risk {
                        RemoteUrlRisk::OutsideProject => {
                            options_ok = false;
                            if let Some(act) = matrix.action_by_id("fs.write.outside") {
                                consider(build_classification(
                                    matrix,
                                    act,
                                    resolver,
                                    MatchedBy::Rule,
                                    0,
                                    1,
                                    stripped.elevated,
                                    stripped.opaque,
                                ));
                            }
                        }
                        RemoteUrlRisk::InsideProjectOrLocal => {
                            options_ok = false;
                        }
                        RemoteUrlRisk::SafeNetwork => {}
                    }
                }
            }
        }
        for remote in [push.remote, push.repo_opt].into_iter().flatten() {
            let treat_as_local = !is_verified_configured_git_remote(remote, eff_ctx);
            if treat_as_local {
                let local_candidate = git_remote_as_local_path(remote).or_else(|| {
                    if !remote.contains("://") && !remote.contains(':') {
                        Some(remote)
                    } else {
                        None
                    }
                });
                if let Some(local_path) = local_candidate {
                    let mut wcls = classify_edit(matrix, eff_ctx, local_path, resolver);
                    if stripped.elevated {
                        wcls.elevated = true;
                        wcls.traits.insert(ActionTrait::Elevated);
                    }
                    if wcls.level >= 85 {
                        consider(wcls);
                    }
                }
            }
        }
    }

    // Structural rule M11 + L1: `git fetch`, `git pull`, and `git ls-remote` reuse
    // `is_verified_configured_git_remote_for(..., false)` and inspect configured remote `url`s
    // (including `git fetch --all` and bare invocations). Non-configured names or local paths
    // inside the project (or URLs/`ext::...`) floor at 85; local paths or `file://` URLs outside
    // the project (direct or configured in `.git/config`) escalate to 101.
    if cmd0 == "git"
        && matches!(
            argv.get(1).map(String::as_str),
            Some("fetch" | "pull" | "ls-remote")
        )
    {
        let sub = argv[1].as_str();
        let remotes = extract_git_remote_operands(sub, argv);
        let has_all_flag = sub == "fetch"
            && argv
                .iter()
                .skip(2)
                .take_while(|a| a.as_str() != "--")
                .any(|a| a == "--all");
        if let Some(run_root) = eff_ctx.run_root.as_deref() {
            if run_root.exists() {
                if let Some(repo) = resolve_git_repo_for_dir(run_root, eff_ctx) {
                    let mut worst_risk = RemoteUrlRisk::SafeNetwork;
                    if remotes.is_empty() || has_all_flag {
                        worst_risk = evaluate_configured_remote_url_risk(
                            &repo,
                            None,
                            false,
                            &stripped.env_assignments,
                            eff_ctx,
                        );
                    }
                    for &r in &remotes {
                        let risk = evaluate_configured_remote_url_risk(
                            &repo,
                            Some(r),
                            false,
                            &stripped.env_assignments,
                            eff_ctx,
                        );
                        worst_risk = worse_remote_url_risk(worst_risk, risk);
                    }
                    match worst_risk {
                        RemoteUrlRisk::OutsideProject => {
                            options_ok = false;
                            if let Some(act) = matrix.action_by_id("fs.write.outside") {
                                consider(build_classification(
                                    matrix,
                                    act,
                                    resolver,
                                    MatchedBy::Rule,
                                    0,
                                    1,
                                    stripped.elevated,
                                    stripped.opaque,
                                ));
                            }
                        }
                        RemoteUrlRisk::InsideProjectOrLocal => {
                            options_ok = false;
                        }
                        RemoteUrlRisk::SafeNetwork => {}
                    }
                }
            }
        }
        for remote in remotes {
            if !is_verified_configured_git_remote_for(remote, false, eff_ctx) {
                options_ok = false;
                let local_candidate = git_remote_as_local_path(remote).or_else(|| {
                    if !remote.contains("://") && !remote.contains(':') {
                        Some(remote)
                    } else {
                        None
                    }
                });
                if let Some(local_path) = local_candidate {
                    let mut wcls = classify_edit(matrix, eff_ctx, local_path, resolver);
                    if stripped.elevated {
                        wcls.elevated = true;
                        wcls.traits.insert(ActionTrait::Elevated);
                    }
                    if wcls.level >= 85 {
                        consider(wcls);
                    }
                }
            }
        }
    }

    // Structural rule H12 + H19 + H20 + H21 + M9/M10:
    // - H20 + H21: Git commands that can print file content are governed by strict per-subcommand
    //   allowlists (`GitContentPolicy`):
    //   - `Floor85`: always floors at 85 regardless of `.git/index`.
    //   - `RequireCleanIndex`: stays low only if `.git/index` checks `Clean` (no shared-list
    //     sensitive file tracked, and parser did not fail closed).
    //   - `AllowLow`: verified summary/metadata-only form.
    // - When `run_root` exists on disk:
    //   - H12: `git -C <dir>` or post-`cd` `git` running inside a different git repo than the
    //     run's own repo -> floor at 85.
    //   - Index check runs for `GitContentPolicy::RequireCleanIndex` and H19 (`git push`).
    if cmd0 == "git" {
        let content_policy = classify_git_content_policy(argv, eff_ctx);
        if content_policy == GitContentPolicy::Floor85 {
            options_ok = false;
        }
        if let Some(run_root) = eff_ctx.run_root.as_deref() {
            if run_root.exists() {
                let run_repo = resolve_git_repo_for_dir(run_root, eff_ctx);
                let eff_dir = eff_ctx.cwd.as_deref().unwrap_or(run_root);
                let eff_repo = resolve_git_repo_for_dir(eff_dir, eff_ctx);
                let different_repo = match (&run_repo, &eff_repo) {
                    (Some(rr), Some(er)) => rr.git_dir != er.git_dir,
                    (None, Some(_)) => true,
                    (Some(_), None) => true,
                    (None, None) => false,
                };
                if different_repo {
                    options_ok = false;
                }
                let needs_index_check = content_policy == GitContentPolicy::RequireCleanIndex
                    || argv.get(1).map(String::as_str) == Some("push");
                if needs_index_check {
                    if let Some(ref repo) = eff_repo {
                        if repo_index_check_sensitive(repo, eff_ctx)
                            == IndexCheckOutcome::MayContainSensitive
                        {
                            options_ok = false;
                        }
                    }
                }
            }
        }
    }

    // Structural rule H10: `git show <rev>:<path>`, `git show :<path>`, and
    // `git cat-file -p <rev>:<path>` expose file contents from git objects/index; strip the
    // `<rev>:` (and optional `:0:`..`:3:` stage) prefix and classify the path as a read.
    if cmd0 == "git" && matches!(argv.get(1).map(String::as_str), Some("show" | "cat-file")) {
        let mut after_dd = false;
        for arg in argv.iter().skip(2) {
            if !after_dd && arg == "--" {
                after_dd = true;
                continue;
            }
            if !after_dd && arg.starts_with('-') {
                continue;
            }
            if let Some(path_part) = strip_git_rev_path_prefix(arg) {
                let mut rcls = classify_read(matrix, eff_ctx, path_part, resolver);
                if rcls.level > 1 {
                    if stripped.elevated {
                        rcls.elevated = true;
                        rcls.traits.insert(ActionTrait::Elevated);
                    }
                    consider(rcls);
                }
            }
        }
    }

    // Structural rule H6: `kubectl get secret(s)` (with `-o != name` or `--raw`) and
    // `kubectl describe secret` reveal Secret values -> `secret.reveal` (101).
    if cmd0 == "kubectl" && kubectl_reveals_secrets(argv) {
        if let Some(act) = matrix.action_by_id("secret.reveal") {
            consider(build_classification(
                matrix,
                act,
                resolver,
                MatchedBy::Rule,
                0,
                1,
                stripped.elevated,
                stripped.opaque,
            ));
        }
    }

    // Structural rule B3: check value-taking path options and URL schemes on cargo, curl/wget,
    // npm/pnpm/yarn, pip, bundle, dotnet, xcodebuild, and xcrun simctl.
    {
        let (b3_reads, b3_writes, b3_floor_85) = extract_b3_option_paths_and_schemes(cmd0, argv);
        if b3_floor_85 {
            options_ok = false;
        }
        for rp in b3_reads {
            let mut rcls = classify_read(matrix, eff_ctx, &rp, resolver);
            // For `xcodebuild` / `xcrun simctl` paths (`-project`, `-workspace`, `-xcconfig`,
            // `simctl install`, `simctl addmedia`, `simctl keychain`), any target outside the
            // run worktree (including parent project paths or unplaceable paths) escalates to
            // `fs.read.outside` (90).
            if matches!(cmd0, "xcodebuild" | "xcrun") && rcls.level < 90 {
                let resolved = resolve_logical_path_for_ctx(&rp, eff_ctx.cwd.as_deref(), eff_ctx);
                if infer_path_scope(&resolved, eff_ctx) != Some("run") {
                    if let Some(act) = matrix.action_by_id("fs.read.outside") {
                        rcls = build_classification(
                            matrix,
                            act,
                            resolver,
                            MatchedBy::Rule,
                            0,
                            1,
                            stripped.elevated,
                            stripped.opaque,
                        );
                    }
                }
            }
            if stripped.elevated {
                rcls.elevated = true;
                rcls.traits.insert(ActionTrait::Elevated);
            }
            consider(rcls);
        }
        for wp in b3_writes {
            let mut wcls = classify_edit(matrix, eff_ctx, &wp, resolver);
            if stripped.elevated {
                wcls.elevated = true;
                wcls.traits.insert(ActionTrait::Elevated);
            }
            // Only escalate for outside-project paths (or locked/sensitive targets >= 85);
            // an in-project `--manifest-path Cargo.toml` stays at `cargo`'s normal level.
            if wcls.level >= 85 {
                consider(wcls);
            }
        }
    }

    // Structural rule B4: `printf -v NAME ...` assigns a shell variable (same rules as env prefix).
    let printf_vars = extract_printf_var_assignments(argv);
    let printf_assigns_var = !printf_vars.is_empty();
    if printf_assigns_var {
        if let Some(env_cls) = evaluate_env_assignments(
            matrix,
            eff_ctx,
            &printf_vars,
            stripped.elevated,
            resolver,
            depth,
        ) {
            consider(env_cls);
        }
    }

    // Classify git `-c alias.*=!...` inline scripts and escalate dangerous `-c` keys (`core.*`,
    // `core.fsmonitor`, `core.hooksPath`, `core.pager`, `include.*`, `--config-env`, etc.).
    if let Some(ref pg) = peeled_git {
        if pg.hook_config {
            if let Some(act) = matrix.action_by_id("fs.write.git_hooks") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    true,
                ));
            }
        } else if pg.dangerous_config {
            consider(bash_fallback(
                matrix,
                eff_ctx,
                resolver,
                stripped.elevated,
                true,
                0,
                1,
            ));
        }
        for script in &pg.inline_scripts {
            consider(bash_fallback(
                matrix,
                eff_ctx,
                resolver,
                stripped.elevated,
                true,
                0,
                1,
            ));
            let mut sub_cls = classify_bash_depth(matrix, eff_ctx, script, resolver, depth + 1);
            sub_cls.elevated |= stripped.elevated;
            sub_cls.opaque_wrapper = true;
            if sub_cls.elevated {
                sub_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(sub_cls);
        }

        // Outside git repository / work-tree detection via `-C`, `--work-tree`, `--git-dir`,
        // `GIT_DIR`/`GIT_WORK_TREE`/`GIT_COMMON_DIR`/`GIT_INDEX_FILE`, or current `cwd`.
        let git_cwd_outside = eff_ctx.cwd.as_deref().is_some_and(|c| {
            let cwd_res = ResolvedPath {
                path: normalize_path(c),
                raw_joined: c.to_path_buf(),
                unplaceable: false,
                expanded_raw: c.to_string_lossy().into_owned(),
            };
            matches!(
                infer_path_scope(&cwd_res, eff_ctx),
                Some("outside") | Some("project")
            )
        });
        let git_env_dir_outside = stripped.env_assignments.iter().any(|(k, v)| {
            matches!(
                k.as_str(),
                "GIT_WORK_TREE" | "GIT_DIR" | "GIT_COMMON_DIR" | "GIT_INDEX_FILE"
            ) && resolve_logical_paths_ctx(v, ctx.cwd.as_deref().or(ctx.run_root.as_deref()), ctx)
                .iter()
                .any(|r| {
                    r.unplaceable
                        || matches!(infer_path_scope(r, ctx), Some("outside") | Some("project"))
                })
        });
        if (pg.git_dir_outside || pg.explicit_dir_outside || git_cwd_outside || git_env_dir_outside)
            && argv.len() >= 2
        {
            let target_action_id = if is_git_readonly_subcommand(argv) {
                "fs.read.outside"
            } else if matches!(argv.get(1).map(String::as_str), Some("clean" | "rm")) {
                "fs.delete.outside"
            } else {
                "fs.write.outside"
            };
            if let Some(act) = matrix.action_by_id(target_action_id) {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }

        // `git worktree add <outside-path>` writes outside the run folder (101).
        if let Some(wt_target) = extract_git_worktree_add_target(argv) {
            let mut wt_cls = classify_edit(matrix, eff_ctx, &wt_target, resolver);
            if wt_cls.level > 25 {
                wt_cls.elevated |= stripped.elevated;
                if wt_cls.elevated {
                    wt_cls.traits.insert(ActionTrait::Elevated);
                }
                consider(wt_cls);
            }
        }

        // Git embedded commands (`rebase -x`, `bisect run`, `submodule foreach`, `filter-branch`,
        // `difftool -x`, `grep -O`, `clone/fetch/pull --upload-pack`, `push --receive-pack/--exec`).
        for ecmd in extract_git_embedded_commands(argv) {
            consider(bash_fallback(
                matrix,
                eff_ctx,
                resolver,
                stripped.elevated,
                true,
                0,
                1,
            ));
            let mut sub_cls = classify_bash_depth(matrix, eff_ctx, &ecmd, resolver, depth + 1);
            sub_cls.elevated |= stripped.elevated;
            sub_cls.opaque_wrapper = true;
            if sub_cls.elevated {
                sub_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(sub_cls);
        }

        // `git commit -F/--file/-t/--template <file>` reads the given file.
        for f in extract_git_commit_read_files(argv) {
            let mut rcls = classify_read(matrix, eff_ctx, &f, resolver);
            if rcls.level > 1 {
                rcls.elevated |= stripped.elevated;
                if rcls.elevated {
                    rcls.traits.insert(ActionTrait::Elevated);
                }
                consider(rcls);
            }
        }
    }

    // `git config` writing any key outside the safe allowlist (`core.fsmonitor`, `core.hooksPath`,
    // `gpg.program`, `diff.*.textconv`, `remote.*.uploadpack`, `alias.*`, `include.*`, etc.)
    // escalates to `fs.write.git_hooks` (90). Read-only queries (`--list`, `--get*`, git 2.46+
    // `git config get/list`, or single-positional `git config <key>` with no mutating flag) map
    // H27: `git config` reads vs writes:
    // - Writing any key outside `is_safe_git_config_key` escalates to `fs.write.git_hooks` (90).
    // - Read queries stay at `git.read` (1) ONLY for:
    //   1. `--local` / `--worktree` reads (without `--global`/`--system`/`--show-origin`/`--show-scope`/`--includes`/`--file`),
    //   2. `-f`/`--file <path>` reads where `<path>` resolves inside the project and is not a secret file,
    //   3. default-scope single-key reads (no listing, no `--get-all`/`get --all`, no `--show-origin`/
    //      `--show-scope`/`--includes`) of an explicitly allowlisted safe key (excluding `remote.<name>.url`
    //      which can embed credentials in global config, and excluding `core.{sshCommand,askPass,hooksPath,fsmonitor}`).
    // - Default-scope listings (`-l`/`--list`/`list`/`--get-regexp`/`get --all`/`--name-only`),
    //   `--show-origin`/`--show-scope`/`--includes`, and non-allowlisted keys floor at 85 (while
    //   `--global`/`--system` stay at `git.config.global` 101).
    let mut is_git_config_readonly = false;
    if cmd0 == "git" && argv.get(1).map(String::as_str) == Some("config") {
        let mut has_local_or_worktree = false;
        let mut has_global_or_system = false;
        let mut has_origin_or_includes = false;
        let mut is_listing_flag = false;
        let mut has_get_flag = false;
        let mut has_get_all_flag = false;
        let mut has_regexp_flag = false;
        let mut has_mut_flag = false;
        let mut file_opt: Option<&str> = None;
        let mut after_dd = false;
        let mut positionals: Vec<&str> = Vec::new();
        let mut skip_next = false;
        let mut next_is_file = false;
        for arg in argv.iter().skip(2) {
            if next_is_file {
                file_opt = Some(arg.as_str());
                next_is_file = false;
                continue;
            }
            if skip_next {
                skip_next = false;
                continue;
            }
            if !after_dd && arg == "--" {
                after_dd = true;
                continue;
            }
            if !after_dd && arg.starts_with('-') {
                let a = arg.as_str();
                if matches!(a, "--local" | "--worktree") {
                    has_local_or_worktree = true;
                }
                if is_git_config_global_or_system_flag(a) {
                    has_global_or_system = true;
                }
                if matches!(a, "--show-origin" | "--show-scope" | "--includes") {
                    has_origin_or_includes = true;
                }
                if matches!(
                    a,
                    "-l" | "--list" | "--get-regexp" | "--get-urlmatch" | "--name-only"
                ) {
                    is_listing_flag = true;
                }
                if matches!(a, "--get" | "--get-color" | "--get-colorbool") {
                    has_get_flag = true;
                }
                if matches!(a, "--get-all" | "--all") {
                    has_get_all_flag = true;
                }
                if a == "--regexp" {
                    has_regexp_flag = true;
                }
                if matches!(
                    a,
                    "--add"
                        | "--replace-all"
                        | "--unset"
                        | "--unset-all"
                        | "--rename-section"
                        | "--remove-section"
                        | "--edit"
                        | "-e"
                        | "--append"
                ) {
                    has_mut_flag = true;
                }
                if matches!(a, "-f" | "--file") {
                    next_is_file = true;
                    continue;
                }
                if let Some(fp) = a.strip_prefix("--file=") {
                    file_opt = Some(fp);
                    continue;
                }
                if matches!(
                    a,
                    "--blob" | "--default" | "--type" | "--comment" | "--url" | "--get-urlmatch"
                ) {
                    skip_next = true;
                }
                continue;
            }
            positionals.push(arg.as_str());
        }
        let is_read_flag = is_listing_flag || has_get_flag || has_get_all_flag;
        let is_v2_list_sub = positionals.first().copied() == Some("list");
        let is_v2_get_sub = positionals.first().copied() == Some("get");
        let is_single_key_read = !has_mut_flag
            && !is_listing_flag
            && !has_get_all_flag
            && !has_regexp_flag
            && ((is_v2_get_sub && positionals.len() == 2)
                || (!is_v2_list_sub
                    && !is_v2_get_sub
                    && positionals.len() == 1
                    && !matches!(positionals[0], "set" | "unset" | "edit")));
        let is_read_query = is_read_flag || is_v2_list_sub || is_v2_get_sub || is_single_key_read;

        if has_global_or_system {
            if let Some(act) = matrix.action_by_id("git.config.global") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }
        if is_read_query && !has_mut_flag && options_ok && !has_global_or_system {
            if let Some(fp) = file_opt {
                let mut rcls = classify_read(matrix, eff_ctx, fp, resolver);
                if rcls.level > 1 {
                    if stripped.elevated {
                        rcls.elevated = true;
                        rcls.traits.insert(ActionTrait::Elevated);
                    }
                    consider(rcls);
                } else if !has_origin_or_includes {
                    is_git_config_readonly = true;
                }
            } else if has_local_or_worktree && !has_origin_or_includes {
                is_git_config_readonly = true;
            } else if !has_origin_or_includes
                && !is_listing_flag
                && !is_v2_list_sub
                && !has_get_all_flag
                && !has_regexp_flag
                && is_single_key_read
            {
                let queried_key = if is_v2_get_sub {
                    positionals.get(1).copied()
                } else {
                    positionals.first().copied()
                };
                if queried_key.is_some_and(is_safe_global_git_config_read_key) {
                    is_git_config_readonly = true;
                }
            }
        }
        let key_arg = if matches!(positionals.first().copied(), Some("set" | "unset")) {
            positionals.get(1).copied()
        } else {
            positionals.first().copied()
        };
        if !is_read_query && key_arg.is_some_and(|k| !is_safe_git_config_key(k)) {
            if let Some(act) = matrix.action_by_id("fs.write.git_hooks") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }
    }

    // `alias name='body'`: recursively classify each alias body (floor at `shell.run` 85).
    if cmd0 == "alias" {
        for arg in argv.iter().skip(1) {
            if arg.starts_with('-') {
                continue;
            }
            if let Some((_, body)) = arg.split_once('=') {
                if !body.trim().is_empty() {
                    consider(bash_fallback(
                        matrix,
                        eff_ctx,
                        resolver,
                        stripped.elevated,
                        true,
                        0,
                        1,
                    ));
                    let mut body_cls =
                        classify_bash_depth(matrix, eff_ctx, body, resolver, depth + 1);
                    body_cls.elevated |= stripped.elevated;
                    body_cls.opaque_wrapper = true;
                    if body_cls.elevated {
                        body_cls.traits.insert(ActionTrait::Elevated);
                    }
                    consider(body_cls);
                }
            }
        }
    }

    // `find -exec` / `-execdir` / `-ok` / `-okdir`: treat as opaque wrapper (floor >= 85) and
    // recursively classify each embedded command.
    let find_exec_cmds = if cmd0 == "find" {
        extract_find_exec_commands(argv)
    } else {
        Vec::new()
    };
    let find_has_exec = !find_exec_cmds.is_empty();
    if find_has_exec {
        consider(bash_fallback(
            matrix,
            eff_ctx,
            resolver,
            stripped.elevated,
            true,
            0,
            1,
        ));
        for inner_argv in &find_exec_cmds {
            let quoted = shell_quote_argv(inner_argv);
            let mut inner_cls = classify_bash_depth(matrix, eff_ctx, &quoted, resolver, depth + 1);
            inner_cls.elevated |= stripped.elevated;
            inner_cls.opaque_wrapper = true;
            if inner_cls.elevated {
                inner_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(inner_cls);
        }
    }

    // Inspect `sed` (strict allowlist + `w`/`W`/`r`/`R`/`e`/`-f`), `awk` (`> "file"`, `system(`, `-f`),
    // `perl -i`/`-pi`, and archive extraction (`tar -x`, `bsdtar -x`, `unzip`, `cpio -i`, `7z x`/`e`, `zstd -d`).
    let sed_info = if cmd0 == "sed" {
        inspect_sed_scripts(argv)
    } else {
        SedInspection {
            write_targets: Vec::new(),
            read_targets: Vec::new(),
            is_opaque: false,
        }
    };
    let sed_w_targets = sed_info.write_targets;
    let sed_r_targets = sed_info.read_targets;
    let sed_opaque = sed_info.is_opaque;
    let (awk_w_targets, awk_opaque) = if cmd0 == "awk" {
        inspect_awk_program(argv)
    } else {
        (Vec::new(), false)
    };
    let perl_in_place = cmd0 == "perl" && perl_is_in_place(argv);
    let is_archive_extract = is_archive_extraction_command(cmd0, argv);

    // `rg --pre <cmd>` / `--pre=<cmd>`: execute preprocessor command (floor >= 85, never `fs.read` 1).
    let rg_pre_cmds = if cmd0 == "rg" {
        extract_rg_pre_commands(argv)
    } else {
        Vec::new()
    };
    let rg_has_pre = !rg_pre_cmds.is_empty();
    for pcmd in &rg_pre_cmds {
        consider(bash_fallback(
            matrix,
            eff_ctx,
            resolver,
            stripped.elevated,
            true,
            0,
            1,
        ));
        let mut sub_cls = classify_bash_depth(matrix, eff_ctx, pcmd, resolver, depth + 1);
        sub_cls.elevated |= stripped.elevated;
        sub_cls.opaque_wrapper = true;
        if sub_cls.elevated {
            sub_cls.traits.insert(ActionTrait::Elevated);
        }
        consider(sub_cls);
    }

    // Archive & `split` command-executing flags (`tar --to-command`/`-I`/`--use-compress-program`/
    // `--checkpoint-action`/`--rsh-command`, `zip -T`/`-TT`/`--unzip-command`, `split --filter`).
    let archive_split_exec_cmds = extract_archive_and_split_exec_commands(cmd0, argv);
    let zip_has_test_flag = cmd0 == "zip"
        && argv.iter().skip(1).any(|a| {
            a == "-T" || a == "--test" || (!a.starts_with("--") && short_flag_contains(a, 'T'))
        });
    let has_archive_exec = !archive_split_exec_cmds.is_empty() || zip_has_test_flag;
    for ecmd in &archive_split_exec_cmds {
        consider(bash_fallback(
            matrix,
            eff_ctx,
            resolver,
            stripped.elevated,
            true,
            0,
            1,
        ));
        let mut sub_cls = classify_bash_depth(matrix, eff_ctx, ecmd, resolver, depth + 1);
        sub_cls.elevated |= stripped.elevated;
        sub_cls.opaque_wrapper = true;
        if sub_cls.elevated {
            sub_cls.traits.insert(ActionTrait::Elevated);
        }
        consider(sub_cls);
    }

    // `osascript -e 'do shell script "..."'`: recursively classify embedded shell scripts.
    if cmd0 == "osascript" {
        for sc in extract_osascript_shell_scripts(argv) {
            consider(bash_fallback(
                matrix,
                eff_ctx,
                resolver,
                stripped.elevated,
                true,
                0,
                1,
            ));
            let mut sub_cls = classify_bash_depth(matrix, eff_ctx, &sc, resolver, depth + 1);
            sub_cls.elevated |= stripped.elevated;
            sub_cls.opaque_wrapper = true;
            if sub_cls.elevated {
                sub_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(sub_cls);
        }
    }

    if sed_opaque || awk_opaque || perl_in_place || is_archive_extract || has_archive_exec {
        consider(bash_fallback(
            matrix,
            eff_ctx,
            resolver,
            stripped.elevated,
            true,
            0,
            1,
        ));
    }

    // Infer command-specific facts (never overriding caller-supplied facts).
    let mut facts = eff_ctx.facts.clone();
    if eff_ctx.sandbox_verified && !facts.contains_key("sandbox") {
        facts.set("sandbox", "verified");
    }
    infer_bash_facts(cmd0, argv, eff_ctx, &mut facts);

    // 1. Universal secret-read inspection across EVERY command (non-flag operands, `@file`,
    //    `k=@file`, `if=file`, `--upload-file`, etc.) so NO command can read secrets below 101
    //    and reading a secret takes priority over generic `fs.write.outside` on a 101 tie.
    for cand in extract_universal_read_operands(cmd0, argv) {
        let read_cls = classify_read(matrix, eff_ctx, &cand, resolver);
        if read_cls.action_id == "fs.read.secrets" {
            let mut c = read_cls;
            c.elevated |= stripped.elevated;
            if c.elevated {
                c.traits.insert(ActionTrait::Elevated);
            }
            consider(c);
        }
    }

    // Route `sed` `r`/`R` file reads through `classify_read` (`sed -n 'r ~/.ssh/id_rsa'` -> 101).
    for src in &sed_r_targets {
        let mut read_cls = classify_read(matrix, eff_ctx, src, resolver);
        if read_cls.level > 1 {
            read_cls.elevated |= stripped.elevated;
            if read_cls.elevated {
                read_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(read_cls);
        }
    }

    // 1b. Route copy, move, and archive sources (`cp`, `mv`, `install`, `rsync`, `tar`, `zip`)
    //     through `classify_read` (catching on-disk symlinks to secrets or outside folders, and
    //     letting in-run `tar -tzf out.tgz` classify as `fs.read` 1).
    //     H12: Copying/moving/rsyncing `.git` as a source is classified like a `.git/` write (90).
    let tar_list = is_tar_list(cmd0, argv) && !has_archive_exec;
    let src_cwd = eff_ctx.cwd.as_deref().or(eff_ctx.run_root.as_deref());
    for src in extract_copy_move_archive_sources(cmd0, argv) {
        if matches!(cmd0, "cp" | "mv" | "rsync")
            && resolve_logical_paths_ctx(&src, src_cwd, eff_ctx)
                .iter()
                .any(|r| {
                    r.path
                        .components()
                        .any(|c| matches!(c, Component::Normal(s) if s == ".git"))
                })
        {
            if let Some(act) = matrix.action_by_id("fs.write.git_hooks") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }
        let mut read_cls = classify_read(matrix, eff_ctx, &src, resolver);
        if tar_list || read_cls.level > 1 {
            read_cls.elevated |= stripped.elevated;
            if read_cls.elevated {
                read_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(read_cls);
        }
    }

    // 1c. Bounded on-disk walk for recursive link-following commands (`grep -R`, `rg -L`/`--follow`,
    //     `find -L`, `cp -rL`, `tar -h`, `rsync -aL`, `zip -r` without `-y`, `ls -LR`/`-HR`,
    //     `chmod`/`chown`/`chgrp` with `-L`/`-H`) to catch nested escaping symlinks.
    if let Some(walk_ops) = recursive_link_follow_operands(cmd0, argv) {
        if let Some(walk_cls) =
            walk_for_escaping_symlinks(matrix, eff_ctx, &walk_ops, stripped.elevated, resolver)
        {
            if matches!(cmd0, "chmod" | "chown" | "chgrp")
                && walk_cls.level >= 90
                && walk_cls.level < ALWAYS_HUMAN
            {
                if let Some(act) = matrix.action_by_id("fs.write.outside") {
                    consider(build_classification(
                        matrix,
                        act,
                        resolver,
                        MatchedBy::Rule,
                        0,
                        1,
                        stripped.elevated,
                        stripped.opaque,
                    ));
                }
            }
            consider(walk_cls);
        }
    }

    // 1d. H10 / M6: Bounded on-disk walk for recursive search and archive/copy commands.
    if let Some(walk_cls) =
        walk_recursive_search_targets(matrix, eff_ctx, cmd0, argv, stripped.elevated, resolver)
    {
        consider(walk_cls);
    }

    // 2. Write-command destinations (`tee`, `cp`, `mv`, `sed -i`/`w`, `curl -o`, `wget -O`,
    //    `dd of=`, `git ... --output`, `sort -o`, `uniq IN OUT`, `touch`, `truncate`, `ln`,
    //    `install`, `chmod`/`chown`/`chgrp`/`chflags`/`xattr`, `tree -o`, `split`, `xxd -r`,
    //    `tar -c`, `zip`, `perl -i`, `find -fprint*`/`-fls`, `awk > "..."`): route EVERY
    //    destination through `classify_edit`.
    let mut write_dests = extract_write_destinations(cmd0, argv);
    write_dests.extend(sed_w_targets);
    write_dests.extend(awk_w_targets);
    let has_write_dests = !write_dests.is_empty();
    if has_write_dests {
        let mut worst_write_scope: Option<&str> = None;
        let cwd = eff_ctx.cwd.as_deref().or(eff_ctx.run_root.as_deref());
        for dst in &write_dests {
            let mut write_cls = classify_edit(matrix, eff_ctx, dst, resolver);
            if stripped.elevated {
                write_cls.elevated = true;
                write_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(write_cls);
            for resolved in resolve_logical_paths_ctx(dst, cwd, eff_ctx) {
                if let Some(sc) = infer_path_scope(&resolved, eff_ctx) {
                    worst_write_scope = Some(worse_path_scope(worst_write_scope, sc));
                }
            }
        }
        // For `curl -o` / `wget -O`, supply `path.scope` so inside-run downloads still match
        // `net.download` (40) while outside-run downloads hit `fs.write.outside` / `schedule.os` (101).
        if matches!(cmd0, "curl" | "wget") && !facts.contains_key("path.scope") {
            if let Some(sc) = worst_write_scope {
                facts.set("path.scope", sc);
            }
        }
    }

    // 2b. `ln -s <outside-target> <link>` creates an escape symlink -> `fs.write.outside` (101).
    if cmd0 == "ln" && ln_is_symbolic(argv) {
        let cwd = eff_ctx.cwd.as_deref().or(eff_ctx.run_root.as_deref());
        let link_dir_owned = extract_ln_created_link_paths(argv).first().and_then(|lp| {
            let resolved_link = resolve_logical_path(lp, cwd, eff_ctx.home_dir.as_deref());
            resolved_link.path.parent().map(Path::to_path_buf)
        });
        let target_base = link_dir_owned.as_deref().or(cwd);
        for target in extract_ln_symlink_targets(argv) {
            let target_outside = resolve_logical_paths_ctx(&target, target_base, eff_ctx)
                .iter()
                .any(|r| {
                    r.unplaceable
                        || matches!(
                            infer_path_scope(r, eff_ctx),
                            Some("outside") | Some("project")
                        )
                });
            if target_outside {
                let mut cls = classify_edit(matrix, eff_ctx, &target, resolver);
                if cls.level < ALWAYS_HUMAN {
                    if let Some(act) = matrix.action_by_id("fs.write.outside") {
                        cls = build_classification(
                            matrix,
                            act,
                            resolver,
                            MatchedBy::Rule,
                            0,
                            1,
                            stripped.elevated,
                            stripped.opaque,
                        );
                    }
                }
                cls.elevated |= stripped.elevated;
                if cls.elevated {
                    cls.traits.insert(ActionTrait::Elevated);
                }
                consider(cls);
            }
        }
    }

    // 3. Dedicated path inspection for file-reading commands (including `bat`, `less`, `jq`, `awk`,
    //    explicit and implicit H26 `git diff --no-index`, etc.) with accurate per-command flag arity.
    let is_find_delete = cmd0 == "find" && argv.iter().any(|a| a == "-delete");
    let find_not_readonly = is_find_delete || find_has_exec || (cmd0 == "find" && has_write_dests);
    let is_git_diff_no_index = cmd0 == "git" && git_diff_is_effective_no_index(argv, eff_ctx);
    if (is_file_read_command(cmd0, argv) || is_git_diff_no_index)
        && !find_not_readonly
        && !sed_opaque
        && !awk_opaque
        && !rg_has_pre
    {
        let path_args = extract_read_command_paths(cmd0, argv);
        let mut worst_scope: Option<&str> = None;
        let cwd = eff_ctx.cwd.as_deref().or(eff_ctx.run_root.as_deref());
        for p in &path_args {
            let read_cls = classify_read(matrix, eff_ctx, p, resolver);
            if read_cls.level > 1 {
                let mut elevated_read = read_cls;
                elevated_read.elevated |= stripped.elevated;
                if elevated_read.elevated {
                    elevated_read.traits.insert(ActionTrait::Elevated);
                }
                consider(elevated_read);
            }
            for resolved in resolve_logical_paths_ctx(p, cwd, eff_ctx) {
                if let Some(sc) = infer_path_scope(&resolved, eff_ctx) {
                    worst_scope = Some(worse_path_scope(worst_scope, sc));
                }
            }
        }
        if !facts.contains_key("path.scope") {
            if let Some(sc) = worst_scope {
                facts.set("path.scope", sc);
            } else if path_args.is_empty() && !is_git_diff_no_index {
                if let Some(cwd_p) = cwd {
                    let cwd_res = ResolvedPath {
                        path: normalize_path(cwd_p),
                        raw_joined: cwd_p.to_path_buf(),
                        unplaceable: false,
                        expanded_raw: cwd_p.to_string_lossy().into_owned(),
                    };
                    if let Some(sc) = infer_path_scope(&cwd_res, eff_ctx) {
                        facts.set("path.scope", sc);
                    }
                }
            }
        }
    }

    // 4. `find ... -delete`: classify by target scope and whether the repo root/.git is wiped.
    if is_find_delete {
        let start_paths = extract_find_start_paths(argv);
        let cwd = eff_ctx.cwd.as_deref().or(eff_ctx.run_root.as_deref());
        let has_filter = find_has_filter_predicate(argv);
        let mut worst_scope: Option<&str> = None;
        let mut hits_repo_data = false;
        for p in &start_paths {
            for resolved in resolve_logical_paths_ctx(p, cwd, eff_ctx) {
                if !has_filter && targets_repo_data(&resolved, eff_ctx) {
                    hits_repo_data = true;
                }
                if let Some(sc) = infer_path_scope(&resolved, eff_ctx) {
                    worst_scope = Some(worse_path_scope(worst_scope, sc));
                }
            }
        }
        if let Some(sc) = worst_scope {
            if !facts.contains_key("path.scope") {
                facts.set("path.scope", sc);
            }
        }
        if hits_repo_data && worst_scope != Some("outside") {
            if let Some(act) = matrix.action_by_id("fs.delete.repo_data") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        } else if worst_scope == Some("project") {
            if let Some(act) = matrix.action_by_id("fs.delete.project_other") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }
    }

    // 5. `rm` / `rmdir` / `unlink` / `shred -u`: catch repo-root / `.git` deletion (`rm -rf ./`,
    //    `rm -rf $PWD`, `rm -rf $(pwd)`, `rm -rf ./.git`, `rm -rf $PWD/.git`), outside deletions
    //    (`unlink ~/.zshrc`, `shred -u ~/.zshrc`, `rm -rf {src,~}`), and untracked/unknown
    //    single-file deletion inside `run` (`fs.delete.untracked`, 50).
    let is_shred_remove = cmd0 == "shred" && shred_removes_files(argv);
    if matches!(cmd0, "rm" | "rmdir" | "unlink") || is_shred_remove {
        let cwd = eff_ctx.cwd.as_deref().or(eff_ctx.run_root.as_deref());
        let del_paths = if cmd0 == "shred" {
            extract_shred_targets(argv)
        } else {
            let mut out = Vec::new();
            let mut after_dd = false;
            for arg in argv.iter().skip(1) {
                if !after_dd && arg == "--" {
                    after_dd = true;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    continue;
                }
                out.push(arg.clone());
            }
            out
        };
        let mut worst_del_scope: Option<&str> = None;
        for arg in &del_paths {
            for resolved in resolve_logical_paths_ctx(arg, cwd, eff_ctx) {
                if let Some(sc) = infer_path_scope(&resolved, eff_ctx) {
                    worst_del_scope = Some(worse_path_scope(worst_del_scope, sc));
                }
                if targets_repo_data(&resolved, eff_ctx) {
                    if let Some(act) = matrix.action_by_id("fs.delete.repo_data") {
                        consider(build_classification(
                            matrix,
                            act,
                            resolver,
                            MatchedBy::Rule,
                            0,
                            1,
                            stripped.elevated,
                            stripped.opaque,
                        ));
                    }
                }
            }
        }
        if is_shred_remove {
            let act_id = match worst_del_scope {
                Some("outside") => Some("fs.delete.outside"),
                Some("project") => Some("fs.delete.project_other"),
                Some("run") => Some("fs.delete.untracked"),
                _ => None,
            };
            if let Some(act) = act_id.and_then(|id| matrix.action_by_id(id)) {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }
        if matches!(cmd0, "rm" | "unlink")
            && facts.get("path.scope") == Some("run")
            && facts.get("path.tracked") != Some("true")
        {
            if let Some(act) = matrix.action_by_id("fs.delete.untracked") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    u16::from(!facts.contains_key("path.tracked")),
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }
    }

    // Evaluate all matrix `Bash(...)` rules against the normalized command.
    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    let is_git_push = cmd0 == "git" && argv.get(1).map(String::as_str) == Some("push");
    let is_git_push_force = is_git_push
        && argv.iter().skip(2).any(|a| {
            a == "--force" || a == "-f" || short_flag_contains(a, 'f') || a.starts_with('+')
        });
    let is_git_push_force_with_lease = is_git_push
        && argv
            .iter()
            .skip(2)
            .any(|a| a.starts_with("--force-with-lease"))
        && !is_git_push_force;
    let is_git_push_delete = is_git_push
        && argv.iter().skip(2).any(|a| {
            a == "--delete" || a == "-d" || short_flag_contains(a, 'd') || a.starts_with(':')
        });
    let is_git_commit = cmd0 == "git" && argv.get(1).map(String::as_str) == Some("commit");
    let is_git_commit_amend = is_git_commit && argv.iter().skip(2).any(|a| a == "--amend");
    let is_git_commit_no_verify = is_git_commit && git_commit_has_no_verify(argv);
    let is_git_branch_readonly = cmd0 == "git"
        && argv.get(1).map(String::as_str) == Some("branch")
        && (argv.len() == 2
            || argv[2..].iter().all(|a| {
                matches!(
                    a.as_str(),
                    "--list"
                        | "-l"
                        | "-a"
                        | "--all"
                        | "-r"
                        | "--remotes"
                        | "-v"
                        | "-vv"
                        | "--verbose"
                        | "--show-current"
                )
            }));
    let is_git_branch_delete = cmd0 == "git"
        && argv.get(1).map(String::as_str) == Some("branch")
        && argv[2..].iter().any(|a| {
            matches!(a.as_str(), "-d" | "-D" | "--delete")
                || (!a.starts_with("--")
                    && (short_flag_contains(a, 'd') || short_flag_contains(a, 'D')))
        });
    let is_git_switch_create = cmd0 == "git"
        && argv.get(1).map(String::as_str) == Some("switch")
        && argv.iter().skip(2).any(|a| {
            matches!(a.as_str(), "-c" | "-C" | "--create" | "--force-create")
                || a.starts_with("--create=")
                || a.starts_with("--force-create=")
                || (!a.starts_with("--")
                    && (short_flag_contains(a, 'c') || short_flag_contains(a, 'C')))
        });
    let is_git_switch_plain =
        cmd0 == "git" && argv.get(1).map(String::as_str) == Some("switch") && !is_git_switch_create;
    let is_git_bare_exec_path =
        cmd0 == "git" && argv.len() == 2 && argv.get(1).map(String::as_str) == Some("--exec-path");

    // Syntactic git escalations that bundled flags or refspecs could otherwise hide:
    // - `git commit -nm x` / `git commit -m x -n` -> `checks.skip.local` (101)
    if is_git_commit_no_verify {
        if let Some(act) = matrix.action_by_id("checks.skip.local") {
            let level = matrix
                .effective_level_with(&act.id, resolver)
                .map_or(act.level, |(l, _)| l);
            candidates.push(MatchedCandidate {
                action: act,
                rule_key: "Bash(git commit * --no-verify*)",
                has_when: false,
                level,
            });
        }
    }
    // - `git push origin HEAD:refs/heads/main` (non-forced push to default) -> `git.push.default` (97)
    if is_git_push
        && !is_git_push_force
        && !is_git_push_force_with_lease
        && !is_git_push_delete
        && facts.get("branch.is_default") == Some("true")
    {
        if let Some(act) = matrix.action_by_id("git.push.default") {
            let level = matrix
                .effective_level_with(&act.id, resolver)
                .map_or(act.level, |(l, _)| l);
            candidates.push(MatchedCandidate {
                action: act,
                rule_key: "Bash(git push * main*)",
                has_when: true,
                level,
            });
        }
    }

    // - `docker run` / `podman run` with outside-project bind mount (`-v ~:/h`, `--mount ...`) -> `container.run.host` (95)
    if matches!(cmd0, "docker" | "podman")
        && argv.get(1).map(String::as_str) == Some("run")
        && facts.get("mounts.outside_project") == Some("true")
    {
        if let Some(act) = matrix.action_by_id("container.run.host") {
            let level = matrix
                .effective_level_with(&act.id, resolver)
                .map_or(act.level, |(l, _)| l);
            candidates.push(MatchedCandidate {
                action: act,
                rule_key: "Bash(docker run * -v ~*)",
                has_when: false,
                level,
            });
        }
    }

    for action in &matrix.actions {
        for rule in &action.match_rules {
            let Some(pattern) = rule.strip_prefix("Bash(").and_then(|s| s.strip_suffix(')')) else {
                continue;
            };
            // Skip template placeholders already handled via confirmed command lists.
            if pattern.contains("${project.test_command}")
                || pattern.contains("${project.lint_command}")
                || pattern.contains("${project.preview_command}")
            {
                continue;
            }
            // Skip bare `Bash(*)` during specific matching; sandbox fallback handles it cleanly
            // ONLY when no more specific rule matches.
            if pattern == "*" {
                continue;
            }
            // `find` with `-delete`/`-exec*`/`-ok*`/`-fprint*`/`-fls`, mutating/exec `sed`/`awk`,
            // or `rg --pre` must NEVER match `fs.read` (1).
            if (find_not_readonly || sed_opaque || awk_opaque || rg_has_pre)
                && action.id == "fs.read"
            {
                continue;
            }
            // Prevent `git.config.local` (85) from swallowing pure read-only `git config` queries.
            if action.id == "git.config.local" && is_git_config_readonly {
                continue;
            }
            // Prevent `git.branch.create` (`Bash(git branch *)`, `Bash(git switch:*)`) from matching
            // read-only branch listing, branch deletion, or plain `git switch <branch>` (checkout).
            if action.id == "git.branch.create"
                && (is_git_branch_readonly || is_git_branch_delete || is_git_switch_plain)
            {
                continue;
            }
            // Prevent plain `git.commit` (30) from masking `git commit --amend` when pushed/unknown.
            if action.id == "git.commit" && is_git_commit_amend {
                continue;
            }
            // Prevent `Bash(git push * --force*)` on `git.push.force.shared` from matching
            // `--force-with-lease` directly (if `git.push.force.own`'s `when` fails, we escalate
            // to `git.push.force.shared` below).
            if action.id == "git.push.force.shared"
                && is_git_push_force_with_lease
                && pattern.contains("--force")
            {
                continue;
            }
            // Prevent `git.push` (60) from matching remote branch deletion (`git push origin -d br` / `:br`).
            if action.id == "git.push" && is_git_push_delete {
                continue;
            }

            let expanded_pat = expand_bash_template(pattern, eff_ctx);
            let matched = bash_pattern_matches(&expanded_pat, inner)
                || (pattern.starts_with("HUSKY=0") && bash_pattern_matches(&expanded_pat, segment));
            if matched && evaluate_when(matrix, action, &facts, &mut unknown_facts) {
                let level = matrix
                    .effective_level_with(&action.id, resolver)
                    .map_or(action.level, |(l, _)| l);
                candidates.push(MatchedCandidate {
                    action,
                    rule_key: rule.as_str(),
                    has_when: !action.when.is_empty(),
                    level,
                });
            }
        }
    }

    // If `--force-with-lease` was used and `git.push.force.own` did NOT qualify (unknown/shared/default),
    // escalate to `git.push.force.shared` (101) — worst-case fallback!
    if is_git_push_force_with_lease
        && !candidates
            .iter()
            .any(|c| c.action.id == "git.push.force.own")
    {
        if let Some(act) = matrix.action_by_id("git.push.force.shared") {
            let level = matrix
                .effective_level_with(&act.id, resolver)
                .map_or(act.level, |(l, _)| l);
            candidates.push(MatchedCandidate {
                action: act,
                rule_key: "Bash(git push * --force-with-lease*)",
                has_when: false,
                level,
            });
        }
    }

    // Read-only `git branch`, bare `git --exec-path`, or read-only `git config` -> `git.read` (1).
    if (is_git_branch_readonly || is_git_bare_exec_path || is_git_config_readonly)
        && candidates.is_empty()
    {
        if let Some(act) = matrix.action_by_id("git.read") {
            let level = matrix
                .effective_level_with(&act.id, resolver)
                .map_or(act.level, |(l, _)| l);
            candidates.push(MatchedCandidate {
                action: act,
                rule_key: "Bash(git branch --list:*)",
                has_when: false,
                level,
            });
        }
    }

    // Pure output/no-op shell builtins (`echo`, `printf`, `true`, `:`) and non-in-place read-only
    // `sed` (without `w`/`e`/`-f`, inside run/project) count as `fs.read` (1); any redirect
    // destination (`>`, `>>`, `<>`) or substitution is already evaluated separately via `consider`.
    let is_harmless_echo_or_noop = matches!(cmd0, "echo" | "printf" | "true" | "false" | ":")
        && !printf_assigns_var
        && !untrusted_command_path
        && options_ok
        && !stripped.elevated
        && !stripped.opaque
        && !shadowed_by_def
        && !has_non_harmless_env;
    let is_readonly_sed = cmd0 == "sed"
        && !sed_is_in_place(argv)
        && !sed_opaque
        && !has_write_dests
        && !untrusted_command_path
        && options_ok
        && !stripped.elevated
        && !stripped.opaque
        && !shadowed_by_def
        && !has_non_harmless_env
        && matches!(facts.get("path.scope"), Some("run" | "project"));
    if (is_harmless_echo_or_noop || is_readonly_sed) && candidates.is_empty() {
        if let Some(act) = matrix.action_by_id("fs.read") {
            let level = matrix
                .effective_level_with(&act.id, resolver)
                .map_or(act.level, |(l, _)| l);
            candidates.push(MatchedCandidate {
                action: act,
                rule_key: "Bash(echo:*)",
                has_when: false,
                level,
            });
        }
    }

    if let Some(winner) = select_winner(&candidates) {
        consider(build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            stripped.elevated,
            stripped.opaque,
        ));
    }

    drop(consider);
    if !options_ok && best.as_ref().is_none_or(|b| b.level < 85) {
        best = Some(bash_fallback(
            matrix,
            eff_ctx,
            resolver,
            stripped.elevated,
            true,
            0,
            1,
        ));
    }

    if eff_ctx.is_path_budget_exceeded() {
        return unknown_classification(1);
    }

    best.unwrap_or_else(|| {
        bash_fallback(
            matrix,
            eff_ctx,
            resolver,
            stripped.elevated,
            stripped.opaque,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
        )
    })
}

fn bash_fallback(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    resolver: &dyn LevelResolver,
    elevated: bool,
    opaque_wrapper: bool,
    facts_unknown: u16,
    parts: u16,
) -> Classification {
    let key = if elevated {
        "Bash.elevated"
    } else if ctx.sandbox_verified {
        "Bash.sandboxed"
    } else {
        "Bash"
    };
    if let Some(fb) = matrix.fallback_action(key) {
        build_classification(
            matrix,
            fb,
            resolver,
            MatchedBy::Fallback,
            facts_unknown,
            parts,
            elevated,
            opaque_wrapper,
        )
    } else {
        unknown_classification(parts)
    }
}

fn expand_bash_template(pattern: &str, ctx: &MatchContext) -> String {
    if pattern.contains("${project.root}") {
        if let Some(pr) = ctx.project_root.as_ref().or(ctx.run_root.as_ref()) {
            let pr_s = normalize_path(pr).to_string_lossy().replace('\\', "/");
            return pattern.replace("${project.root}", &pr_s);
        }
    }
    pattern.to_owned()
}

fn worse_path_scope(a: Option<&'static str>, b: &'static str) -> &'static str {
    let rank = |s: &str| match s {
        "run" => 0,
        "project" => 1,
        _ => 2,
    };
    match a {
        Some(prev) if rank(prev) >= rank(b) => prev,
        _ => b,
    }
}

/// Checks whether a git commit invocation passes `-n` / `--no-verify` (including combined short
/// flag clusters like `-nm`, `-an`, `-anm` before `--`).
fn git_commit_has_no_verify(argv: &[String]) -> bool {
    let mut i = 2usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if arg == "--" {
            break;
        }
        if arg == "--no-verify" || short_flag_contains(arg, 'n') {
            return true;
        }
        // Skip argument of value-taking flags so `-m -n` isn't mistaken for `-n`.
        if matches!(
            arg,
            "-m" | "-F" | "-C" | "-c" | "--message" | "--file" | "--author" | "--date" | "-t"
        ) {
            i += 2;
            continue;
        }
        i += 1;
    }
    false
}

/// Returns true if `refspec` targets the default branch (`main` or `master`, including
/// `HEAD:main`, `main:main`, `refs/heads/main`, `HEAD:refs/heads/main`).
fn refspec_targets_default_branch(refspec: &str) -> bool {
    let dest = refspec
        .strip_prefix('+')
        .unwrap_or(refspec)
        .rsplit(':')
        .next()
        .unwrap_or("");
    matches!(
        dest,
        "main" | "master" | "refs/heads/main" | "refs/heads/master"
    )
}

/// Returns true if `refspec` targets a Tamma run-owned branch (`tamma/...` or `refs/heads/tamma/...`)
/// without wildcard `*` globs or `..` path-traversal segments (`tamma/x/../../main` -> 85).
fn refspec_targets_tamma_run_branch(refspec: &str) -> bool {
    if refspec.contains('*') || refspec.contains("..") {
        return false;
    }
    let body = refspec.strip_prefix('+').unwrap_or(refspec);
    if body.starts_with(':') {
        return false;
    }
    let dest = body.rsplit(':').next().unwrap_or("");
    (dest.starts_with("tamma/") && dest.len() > "tamma/".len())
        || (dest.starts_with("refs/heads/tamma/") && dest.len() > "refs/heads/tamma/".len())
}

/// Resolved git repository metadata (without spawning any external `git` subprocess).
#[derive(Debug, Clone, PartialEq, Eq)]
struct GitRepoInfo {
    git_dir: PathBuf,
    common_dir: PathBuf,
}

/// Locates the git repository (`git_dir` and `common_dir`, handling both `.git/` directories,
/// worktree/submodule `.git` pointer files with `commondir`, and bare repos with `HEAD`+`objects/`+`refs/`)
/// by walking ancestors from `start`. Never spawns `git`.
fn resolve_git_repo_for_dir(start: &Path, ctx: &MatchContext) -> Option<GitRepoInfo> {
    let mut cur = ctx
        .cached_canonicalize(start)
        .unwrap_or_else(|| normalize_path(start));
    // If `start` does not exist yet on disk, walk up to its nearest existing ancestor.
    while !cur.exists() {
        let parent = cur.parent()?;
        cur = parent.to_path_buf();
    }
    if !cur.is_dir() {
        cur = cur.parent()?.to_path_buf();
    }
    for _ in 0..64 {
        let dot_git = cur.join(".git");
        if let Ok(meta) = std::fs::symlink_metadata(&dot_git) {
            if meta.is_dir() {
                let gd = ctx
                    .cached_canonicalize(&dot_git)
                    .unwrap_or_else(|| normalize_path(&dot_git));
                return Some(GitRepoInfo {
                    common_dir: gd.clone(),
                    git_dir: gd,
                });
            }
            if meta.is_file() {
                if let Ok(content) = std::fs::read_to_string(&dot_git) {
                    if let Some(raw_gd) = content
                        .lines()
                        .find_map(|l| l.trim().strip_prefix("gitdir:"))
                    {
                        let p = Path::new(raw_gd.trim());
                        let gd_joined = if p.is_absolute() {
                            p.to_path_buf()
                        } else {
                            cur.join(p)
                        };
                        let gd = ctx
                            .cached_canonicalize(&gd_joined)
                            .unwrap_or_else(|| normalize_path(&gd_joined));
                        let common_dir = std::fs::read_to_string(gd.join("commondir"))
                            .ok()
                            .and_then(|c| {
                                let t = c.trim();
                                if t.is_empty() {
                                    None
                                } else {
                                    let cp = Path::new(t);
                                    let joined = if cp.is_absolute() {
                                        cp.to_path_buf()
                                    } else {
                                        gd.join(cp)
                                    };
                                    Some(
                                        ctx.cached_canonicalize(&joined)
                                            .unwrap_or_else(|| normalize_path(&joined)),
                                    )
                                }
                            })
                            .unwrap_or_else(|| gd.clone());
                        return Some(GitRepoInfo {
                            git_dir: gd,
                            common_dir,
                        });
                    }
                }
            }
        }
        // Bare repository markers (`HEAD` + `objects/` + `refs/`).
        if cur.join("HEAD").is_file() && cur.join("objects").is_dir() && cur.join("refs").is_dir() {
            return Some(GitRepoInfo {
                common_dir: cur.clone(),
                git_dir: cur,
            });
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        if parent == cur {
            break;
        }
        cur = parent.to_path_buf();
    }
    None
}

fn worse_remote_url_risk(a: RemoteUrlRisk, b: RemoteUrlRisk) -> RemoteUrlRisk {
    match (a, b) {
        (RemoteUrlRisk::OutsideProject, _) | (_, RemoteUrlRisk::OutsideProject) => {
            RemoteUrlRisk::OutsideProject
        }
        (RemoteUrlRisk::InsideProjectOrLocal, _) | (_, RemoteUrlRisk::InsideProjectOrLocal) => {
            RemoteUrlRisk::InsideProjectOrLocal
        }
        _ => RemoteUrlRisk::SafeNetwork,
    }
}

/// Strips unquoted `#`/`;` comments and double quotes from a git config value, interpreting
/// git's backslash escapes (`\\`, `\"`, `\n`, `\t`, `\b`). Returns `None` on unclosed quotes
/// or invalid trailing/unknown escapes so callers fail closed (L5).
fn parse_git_config_value(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in raw.trim().chars() {
        if escaped {
            match ch {
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'b' => out.push('\x08'),
                _ => return None,
            }
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if !in_quotes && matches!(ch, '#' | ';') {
            break;
        }
        out.push(ch);
    }
    if in_quotes || escaped {
        return None;
    }
    Some(out.trim().to_owned())
}

/// Finds the byte index of the closing unquoted `]` of a git config section header starting at `[`.
/// Returns `None` on unclosed `[` or unclosed `"` inside the header (L5).
fn find_git_config_section_close(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'[') {
        return None;
    }
    let mut i = 1usize;
    let mut in_quotes = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if in_quotes {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_quotes = true;
        } else if b == b']' {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Parses a quoted subsection string (`"..."`) from a git config section header, unescaping `\\`
/// and `\"` and rejecting trailing junk or unclosed quotes.
fn parse_git_config_quoted_subsection(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    let mut chars = raw[1..].chars();
    let mut closed = false;
    for ch in chars.by_ref() {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            closed = true;
            break;
        }
        out.push(ch);
    }
    if !closed || escaped || !chars.as_str().trim().is_empty() {
        return None;
    }
    Some(out)
}

/// Returns true iff `s` is a valid git config key name (`[A-Za-z][A-Za-z0-9-]*`).
fn is_valid_git_config_key(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic() && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// H25 + M1: Loads and caches `<common_dir>/packed-refs` once per classification (capped at 4 MiB,
/// bounded by the 150 ms `walk_started` deadline, stored in an `Arc<HashSet<String>>` so lookups
/// are O(1) with zero cloning). Returns `None` on I/O error / size overflow / deadline so callers
/// fail closed.
fn load_repo_packed_refs(repo: &GitRepoInfo, ctx: &MatchContext) -> Option<Arc<HashSet<String>>> {
    if let Some(hit) = ctx
        .eval_state
        .lock()
        .ok()
        .and_then(|s| s.git_packed_refs_cache.get(&repo.common_dir).cloned())
    {
        return hit;
    }

    let walk_started = ctx
        .eval_state
        .lock()
        .ok()
        .map(|mut s| *s.walk_started.get_or_insert_with(std::time::Instant::now))
        .unwrap_or_else(std::time::Instant::now);

    if walk_started.elapsed().as_millis() >= MAX_WALK_DURATION_MS {
        if let Ok(mut s) = ctx.eval_state.lock() {
            s.git_packed_refs_cache
                .insert(repo.common_dir.clone(), None);
        }
        return None;
    }

    let packed_path = repo.common_dir.join("packed-refs");
    let parsed: Option<Arc<HashSet<String>>> = match std::fs::metadata(&packed_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Arc::new(HashSet::new())),
        Err(_) => None,
        Ok(meta) if !meta.is_file() || meta.len() > MAX_PACKED_REFS_BYTES => None,
        Ok(_) => std::fs::read_to_string(&packed_path)
            .ok()
            .and_then(|content| {
                let mut refs = HashSet::new();
                for (line_idx, line) in content.lines().enumerate() {
                    if (line_idx & 1023) == 0
                        && walk_started.elapsed().as_millis() >= MAX_WALK_DURATION_MS
                    {
                        return None;
                    }
                    let t = line.trim();
                    if t.is_empty() || t.starts_with('#') || t.starts_with('^') {
                        continue;
                    }
                    if let Some((_, refname)) = t.split_once(char::is_whitespace) {
                        let r = refname.trim();
                        if !r.is_empty() {
                            refs.insert(r.to_owned());
                            for prefix in ["refs/heads/", "refs/tags/", "refs/remotes/"] {
                                if let Some(short) = r.strip_prefix(prefix) {
                                    refs.insert(short.to_owned());
                                }
                            }
                        }
                    }
                }
                Some(Arc::new(refs))
            }),
    };

    if let Ok(mut s) = ctx.eval_state.lock() {
        s.git_packed_refs_cache
            .insert(repo.common_dir.clone(), parsed.clone());
    }
    parsed
}

/// Shared bounded git-config parser for repo `.git/config` / `config.worktree`, system gitconfigs,
/// and global `~/.gitconfig` / XDG `git/config`.
/// L5: Handles UTF-8 BOM, `\` line continuation (odd trailing backslashes, bounded at 64 KiB/line),
/// and inline keys on the same line after `[section]` headers. Fails closed (`true`) on
/// non-`NotFound` I/O errors (or any `NotFound` when `require_exists` is true), size >
/// `MAX_GIT_CONFIG_BYTES` (1 MiB), entry count > `MAX_GIT_CONFIG_ENTRIES` (10k),
/// `[include]`/`[includeIf]` sections, malformed headers/lines, or exceeding the 150ms deadline.
fn parse_git_config_into(
    path: &Path,
    collect_remotes: bool,
    require_exists: bool,
    remotes: &mut BTreeMap<String, (Vec<String>, Vec<String>)>,
    instead_of: &mut Vec<(String, String)>,
    push_instead_of: &mut Vec<(String, String)>,
    walk_started: std::time::Instant,
) -> bool {
    const MAX_GIT_CONFIG_LINE_BYTES: usize = 64 * 1024;

    enum Section {
        None,
        Remote(String),
        Url(String),
    }

    if path == Path::new("/dev/null") {
        return false;
    }
    if walk_started.elapsed().as_millis() >= MAX_WALK_DURATION_MS {
        return true;
    }
    let meta = match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return require_exists,
        Err(_) => return true,
        Ok(m) => m,
    };
    if !meta.is_file() || meta.len() > MAX_GIT_CONFIG_BYTES {
        return true;
    }
    let Ok(raw_content) = std::fs::read_to_string(path) else {
        return true;
    };
    // L5: Strip leading UTF-8 BOM (`\u{feff}`) before parsing.
    let content = raw_content.strip_prefix('\u{feff}').unwrap_or(&raw_content);

    // Join `\`-continued physical lines (odd number of trailing backslashes outside pure comments).
    let mut logical_lines: Vec<String> = Vec::new();
    let mut pending = String::new();
    let mut continuing = false;
    for (phys_idx, phys) in content.lines().enumerate() {
        if (phys_idx & 1023) == 0 && walk_started.elapsed().as_millis() >= MAX_WALK_DURATION_MS {
            return true;
        }
        if !continuing {
            let trimmed_start = phys.trim_start();
            if trimmed_start.is_empty()
                || trimmed_start.starts_with('#')
                || trimmed_start.starts_with(';')
            {
                continue;
            }
        }
        let trailing_bs = phys.bytes().rev().take_while(|&b| b == b'\\').count();
        if trailing_bs % 2 == 1 {
            pending.push_str(&phys[..phys.len() - 1]);
            if pending.len() > MAX_GIT_CONFIG_LINE_BYTES {
                return true;
            }
            continuing = true;
        } else if continuing {
            pending.push_str(phys);
            if pending.len() > MAX_GIT_CONFIG_LINE_BYTES {
                return true;
            }
            logical_lines.push(std::mem::take(&mut pending));
            continuing = false;
        } else {
            if phys.len() > MAX_GIT_CONFIG_LINE_BYTES {
                return true;
            }
            logical_lines.push(phys.to_owned());
        }
    }
    if continuing {
        // Dangling trailing backslash at EOF -> fail closed.
        return true;
    }

    let mut section = Section::None;
    for (line_idx, line) in logical_lines.iter().enumerate() {
        if (line_idx & 1023) == 0 && walk_started.elapsed().as_millis() >= MAX_WALK_DURATION_MS {
            return true;
        }
        let mut rem = line.trim();
        while !rem.is_empty() {
            if rem.starts_with('#') || rem.starts_with(';') {
                break;
            }
            if rem.starts_with('[') {
                let Some(close_idx) = find_git_config_section_close(rem) else {
                    return true;
                };
                let inner = rem[1..close_idx].trim();
                rem = rem[close_idx + 1..].trim();
                section = Section::None;
                let head_end = inner
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                    .unwrap_or(inner.len());
                let sec_head = &inner[..head_end];
                if sec_head.is_empty() {
                    return true;
                }
                if sec_head.eq_ignore_ascii_case("include")
                    || sec_head.eq_ignore_ascii_case("includeif")
                {
                    return true;
                }
                let rest = &inner[head_end..];
                let subsection: Option<String> = if rest.is_empty() {
                    None
                } else if let Some(dot_sub) = rest.strip_prefix('.') {
                    if dot_sub.is_empty() {
                        return true;
                    }
                    Some(dot_sub.to_ascii_lowercase())
                } else if rest.chars().next().is_some_and(char::is_whitespace) {
                    let r = rest.trim();
                    if r.is_empty() {
                        None
                    } else {
                        let Some(sub) = parse_git_config_quoted_subsection(r) else {
                            return true;
                        };
                        Some(sub)
                    }
                } else {
                    return true;
                };
                if let Some(sub) = subsection {
                    if collect_remotes && sec_head.eq_ignore_ascii_case("remote") {
                        remotes.entry(sub.clone()).or_default();
                        section = Section::Remote(sub);
                    } else if sec_head.eq_ignore_ascii_case("url") {
                        section = Section::Url(sub);
                    }
                }
                if remotes.len() + instead_of.len() + push_instead_of.len() > MAX_GIT_CONFIG_ENTRIES
                {
                    return true;
                }
                continue;
            }

            // Key/value (or boolean key) on the remainder of the line.
            if let Some((key_raw, val_raw)) = rem.split_once('=') {
                let key = key_raw.trim();
                if !is_valid_git_config_key(key) {
                    return true;
                }
                let Some(val) = parse_git_config_value(val_raw) else {
                    return true;
                };
                if !val.is_empty() {
                    match &section {
                        Section::Remote(name) => {
                            let entry = remotes.entry(name.clone()).or_default();
                            if key.eq_ignore_ascii_case("url") {
                                entry.0.push(val);
                            } else if key.eq_ignore_ascii_case("pushurl") {
                                entry.1.push(val);
                            }
                        }
                        Section::Url(base) => {
                            if key.eq_ignore_ascii_case("insteadof") {
                                instead_of.push((val, base.clone()));
                            } else if key.eq_ignore_ascii_case("pushinsteadof") {
                                push_instead_of.push((val, base.clone()));
                            }
                        }
                        Section::None => {}
                    }
                    if remotes.len() + instead_of.len() + push_instead_of.len()
                        > MAX_GIT_CONFIG_ENTRIES
                    {
                        return true;
                    }
                }
                break;
            } else {
                // Boolean key shorthand (`[core] bare`) — strip optional trailing comment and
                // validate key name; fail closed on malformed non-key lines.
                let key_part = rem.split(['#', ';']).next().unwrap_or(rem).trim();
                if !is_valid_git_config_key(key_part) {
                    return true;
                }
                break;
            }
        }
    }
    false
}

/// System gitconfig paths inspected for `url.<base>.insteadOf` / `pushInsteadOf` rewrites (L6).
const SYSTEM_GIT_CONFIG_PATHS: &[&str] = &[
    "/etc/gitconfig",
    "/opt/homebrew/etc/gitconfig",
    "/usr/local/etc/gitconfig",
    "/Library/Developer/CommandLineTools/usr/share/git-core/gitconfig",
    "/Applications/Xcode.app/Contents/Developer/usr/share/git-core/gitconfig",
];

fn env_override_value(cmd_env: &[(String, String)], key: &str) -> Option<String> {
    if let Some((_, v)) = cmd_env.iter().rev().find(|(k, _)| k == key) {
        return Some(v.clone());
    }
    std::env::var(key).ok()
}

fn git_env_bool_is_true(val: &str) -> bool {
    let v = val.trim();
    if v.is_empty() {
        return false;
    }
    if v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
        || v.eq_ignore_ascii_case("off")
        || v == "0"
    {
        return false;
    }
    true
}

/// L3 + L4 + L5 + L6: Loads system gitconfigs, global `~/.gitconfig`, and XDG `git/config` for
/// `insteadOf`/`pushInsteadOf` rules, honouring `GIT_CONFIG_NOSYSTEM`, `GIT_CONFIG_SYSTEM`, and
/// `GIT_CONFIG_GLOBAL` (from command env prefix or process env). Cached once per classification
/// when no command-local git config env override is present.
fn load_global_git_url_rules(
    cmd_env: &[(String, String)],
    ctx: &MatchContext,
) -> GitGlobalUrlRules {
    let has_cmd_override = cmd_env.iter().any(|(k, _)| {
        k.starts_with("GIT_CONFIG_KEY_")
            || k.starts_with("GIT_CONFIG_VALUE_")
            || matches!(
                k.as_str(),
                "GIT_CONFIG_NOSYSTEM"
                    | "GIT_CONFIG_SYSTEM"
                    | "GIT_CONFIG_GLOBAL"
                    | "GIT_CONFIG_COUNT"
                    | "GIT_CONFIG_PARAMETERS"
                    | "XDG_CONFIG_HOME"
                    | "HOME"
            )
    });
    if !has_cmd_override {
        if let Some(hit) = ctx
            .eval_state
            .lock()
            .ok()
            .and_then(|s| s.git_global_url_rules_cache.clone())
        {
            return hit;
        }
    }

    let walk_started = ctx
        .eval_state
        .lock()
        .ok()
        .map(|mut s| *s.walk_started.get_or_insert_with(std::time::Instant::now))
        .unwrap_or_else(std::time::Instant::now);

    let mut rules = GitGlobalUrlRules::default();
    let mut dummy_remotes = BTreeMap::new();
    let mut paths: Vec<(PathBuf, bool)> = Vec::new();
    let base_dir = ctx.cwd.as_deref().or(ctx.run_root.as_deref());

    // 1. System gitconfig(s): `GIT_CONFIG_SYSTEM` overrides `GIT_CONFIG_NOSYSTEM` and default paths.
    if let Some(sys_val) = env_override_value(cmd_env, "GIT_CONFIG_SYSTEM") {
        if !sys_val.is_empty() {
            let rp = resolve_logical_path_for_ctx(&sys_val, base_dir, ctx);
            if rp.unplaceable {
                rules.failed_closed = true;
            } else {
                paths.push((rp.path, true));
            }
        }
    } else {
        let no_system = env_override_value(cmd_env, "GIT_CONFIG_NOSYSTEM")
            .is_some_and(|v| git_env_bool_is_true(&v));
        if !no_system {
            for p in SYSTEM_GIT_CONFIG_PATHS {
                paths.push((PathBuf::from(p), false));
            }
        }
    }

    // 2. Global gitconfig(s): `GIT_CONFIG_GLOBAL` overrides `~/.gitconfig` + XDG `git/config`.
    // L9: A missing (`NotFound`) `GIT_CONFIG_GLOBAL` file counts as empty (matches real git),
    // while non-`NotFound` I/O errors, directories, > 1 MiB, `[include]`, or bad syntax fail closed.
    if let Some(glob_val) = env_override_value(cmd_env, "GIT_CONFIG_GLOBAL") {
        if !glob_val.is_empty() {
            let rp = resolve_logical_path_for_ctx(&glob_val, base_dir, ctx);
            if rp.unplaceable {
                rules.failed_closed = true;
            } else {
                paths.push((rp.path, false));
            }
        }
    } else if let Some(ref home) = ctx.home_dir {
        paths.push((home.join(".gitconfig"), false));
        // Respect `$XDG_CONFIG_HOME` only when `ctx.home_dir` is the process's real home (or when
        // explicitly set in `cmd_env`), so tests with an isolated fake `home_dir` read
        // `<fake_home>/.config/git/config` instead of the developer's ambient XDG config.
        let cmd_xdg = cmd_env
            .iter()
            .rev()
            .find(|(k, _)| k == "XDG_CONFIG_HOME")
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty());
        let using_real_home = default_home_dir()
            .map(canonicalize_if_exists)
            .is_some_and(|dh| &dh == home);
        let xdg_path = if let Some(xdg) = cmd_xdg {
            let rp = resolve_logical_path_for_ctx(&xdg, base_dir, ctx);
            if rp.unplaceable {
                rules.failed_closed = true;
                home.join(".config/git/config")
            } else {
                rp.path.join("git/config")
            }
        } else if using_real_home {
            std::env::var_os("XDG_CONFIG_HOME")
                .filter(|v| !v.is_empty())
                .map(|v| PathBuf::from(v).join("git/config"))
                .unwrap_or_else(|| home.join(".config/git/config"))
        } else {
            home.join(".config/git/config")
        };
        paths.push((xdg_path, false));
    }

    if !rules.failed_closed {
        for (path, require_exists) in paths {
            if parse_git_config_into(
                &path,
                false,
                require_exists,
                &mut dummy_remotes,
                &mut rules.instead_of,
                &mut rules.push_instead_of,
                walk_started,
            ) {
                rules.failed_closed = true;
                break;
            }
        }
    }

    // 3. L8: Honour `GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_n` / `GIT_CONFIG_VALUE_n` and
    //    `GIT_CONFIG_PARAMETERS` (from command env prefix or process env).
    if !rules.failed_closed
        && env_override_value(cmd_env, "GIT_CONFIG_PARAMETERS")
            .is_some_and(|v| !v.trim().is_empty())
    {
        rules.failed_closed = true;
    }
    if !rules.failed_closed {
        if let Some(count_raw) = env_override_value(cmd_env, "GIT_CONFIG_COUNT") {
            let trimmed = count_raw.trim();
            if !trimmed.is_empty() {
                match trimmed.parse::<usize>() {
                    Ok(count) if count <= 256 => {
                        for idx in 0..count {
                            let k_name = format!("GIT_CONFIG_KEY_{idx}");
                            let v_name = format!("GIT_CONFIG_VALUE_{idx}");
                            let (Some(key), Some(val)) = (
                                env_override_value(cmd_env, &k_name),
                                env_override_value(cmd_env, &v_name),
                            ) else {
                                rules.failed_closed = true;
                                break;
                            };
                            let kl = key.to_ascii_lowercase();
                            if kl == "include.path" || kl.starts_with("includeif.") {
                                rules.failed_closed = true;
                                break;
                            }
                            if kl.starts_with("url.") && !val.is_empty() {
                                if kl.ends_with(".insteadof") && key.len() > "url..insteadof".len()
                                {
                                    let base = &key[4..key.len() - ".insteadof".len()];
                                    rules.instead_of.push((val, base.to_owned()));
                                } else if kl.ends_with(".pushinsteadof")
                                    && key.len() > "url..pushinsteadof".len()
                                {
                                    let base = &key[4..key.len() - ".pushinsteadof".len()];
                                    rules.push_instead_of.push((val, base.to_owned()));
                                }
                            }
                        }
                    }
                    _ => {
                        rules.failed_closed = true;
                    }
                }
            }
        }
    }

    if !has_cmd_override {
        if let Ok(mut s) = ctx.eval_state.lock() {
            s.git_global_url_rules_cache = Some(rules.clone());
        }
    }
    rules
}

/// Parses `[remote "<name>"]` (`url`, `pushurl`) and `[url "<base>"]` (`insteadOf`,
/// `pushInsteadOf`) from `<common_dir>/config` (and `<git_dir>/config.worktree`), memoized once
/// per `common_dir` in `PathEvalState` and bounded by L4 caps (1 MiB / 10k entries / 150ms).
fn load_repo_git_config_remotes(repo: &GitRepoInfo, ctx: &MatchContext) -> GitConfigRemotes {
    if let Some(hit) = ctx
        .eval_state
        .lock()
        .ok()
        .and_then(|s| s.git_remotes_cache.get(&repo.common_dir).cloned())
    {
        return hit;
    }

    let walk_started = ctx
        .eval_state
        .lock()
        .ok()
        .map(|mut s| *s.walk_started.get_or_insert_with(std::time::Instant::now))
        .unwrap_or_else(std::time::Instant::now);

    let mut cfg = GitConfigRemotes::default();
    if parse_git_config_into(
        &repo.common_dir.join("config"),
        true,
        false,
        &mut cfg.remotes,
        &mut cfg.instead_of,
        &mut cfg.push_instead_of,
        walk_started,
    ) {
        cfg.failed_closed = true;
    }
    if !cfg.failed_closed
        && repo.git_dir != repo.common_dir
        && parse_git_config_into(
            &repo.git_dir.join("config.worktree"),
            true,
            false,
            &mut cfg.remotes,
            &mut cfg.instead_of,
            &mut cfg.push_instead_of,
            walk_started,
        )
    {
        cfg.failed_closed = true;
    }

    if let Ok(mut s) = ctx.eval_state.lock() {
        s.git_remotes_cache
            .insert(repo.common_dir.clone(), cfg.clone());
    }
    cfg
}

/// Applies longest-prefix `url.<base>.insteadOf` (and `pushInsteadOf` when `is_push`) rewrites
/// across both repo config and global/XDG gitconfig rules (L3).
fn rewrite_git_remote_url(
    raw_url: &str,
    repo_cfg: &GitConfigRemotes,
    global_rules: &GitGlobalUrlRules,
    is_push: bool,
) -> String {
    let apply_tables = |u: &str, a: &[(String, String)], b: &[(String, String)]| -> String {
        let best = a
            .iter()
            .chain(b.iter())
            .filter(|(prefix, _)| !prefix.is_empty() && u.starts_with(prefix.as_str()))
            .max_by_key(|(prefix, _)| prefix.len());
        if let Some((prefix, base)) = best {
            format!("{base}{}", &u[prefix.len()..])
        } else {
            u.to_owned()
        }
    };
    let rewritten = apply_tables(raw_url, &repo_cfg.instead_of, &global_rules.instead_of);
    if is_push {
        apply_tables(
            &rewritten,
            &repo_cfg.push_instead_of,
            &global_rules.push_instead_of,
        )
    } else {
        rewritten
    }
}

/// L1 + L3 + L4: Evaluates the resolved `url` (and `pushurl` when `is_push`) of one configured
/// remote (`Some(name)`) or all configured remotes (`None`, e.g. `git fetch --all` or bare
/// `git fetch`), applying both repo and global/XDG `insteadOf`/`pushInsteadOf` rules:
/// - Local path or `file://` URL outside the project -> `RemoteUrlRisk::OutsideProject` (101)
/// - Local path or `file://` URL inside the project, `ext::...`, or failed-closed config -> `InsideProjectOrLocal` (85)
/// - Network URL -> `SafeNetwork`
fn evaluate_configured_remote_url_risk(
    repo: &GitRepoInfo,
    remote_opt: Option<&str>,
    is_push: bool,
    cmd_env: &[(String, String)],
    ctx: &MatchContext,
) -> RemoteUrlRisk {
    let cfg = load_repo_git_config_remotes(repo, ctx);
    let global_rules = load_global_git_url_rules(cmd_env, ctx);
    let walk_started = ctx
        .eval_state
        .lock()
        .ok()
        .map(|mut s| *s.walk_started.get_or_insert_with(std::time::Instant::now))
        .unwrap_or_else(std::time::Instant::now);

    let mut worst = if cfg.failed_closed || global_rules.failed_closed {
        RemoteUrlRisk::InsideProjectOrLocal
    } else {
        RemoteUrlRisk::SafeNetwork
    };
    // Relative remote URLs in `.git/config` resolve relative to the repo root (`run_root`).
    let base_dir = ctx.run_root.as_deref().or(ctx.cwd.as_deref());

    let check_url = |raw_url: &str| -> RemoteUrlRisk {
        let resolved_url = rewrite_git_remote_url(raw_url, &cfg, &global_rules, is_push);
        if resolved_url.starts_with("ext::") {
            return RemoteUrlRisk::InsideProjectOrLocal;
        }
        let local_path = git_remote_as_local_path(&resolved_url).or_else(|| {
            if !resolved_url.contains("://") && !resolved_url.contains(':') {
                Some(resolved_url.as_str())
            } else {
                None
            }
        });
        if let Some(lp) = local_path {
            let rp = resolve_logical_path_for_ctx(lp, base_dir, ctx);
            match infer_path_scope(&rp, ctx) {
                Some("run" | "project") => RemoteUrlRisk::InsideProjectOrLocal,
                _ => RemoteUrlRisk::OutsideProject,
            }
        } else {
            RemoteUrlRisk::SafeNetwork
        }
    };

    if let Some(name) = remote_opt {
        if let Some((urls, pushurls)) = cfg.remotes.get(name) {
            for u in urls {
                worst = worse_remote_url_risk(worst, check_url(u));
            }
            if is_push {
                for u in pushurls {
                    worst = worse_remote_url_risk(worst, check_url(u));
                }
            }
        }
    } else {
        for (idx, (urls, pushurls)) in cfg.remotes.values().enumerate() {
            if (idx & 255) == 0 && walk_started.elapsed().as_millis() >= MAX_WALK_DURATION_MS {
                return worse_remote_url_risk(worst, RemoteUrlRisk::InsideProjectOrLocal);
            }
            for u in urls {
                worst = worse_remote_url_risk(worst, check_url(u));
            }
            if is_push {
                for u in pushurls {
                    worst = worse_remote_url_risk(worst, check_url(u));
                }
            }
            if worst == RemoteUrlRisk::OutsideProject {
                return worst;
            }
        }
    }
    worst
}

/// Returns true if `<name>`, `<name>.git`, or `<name>/.git` exists relative to `cwd` (or matches
/// a link created earlier in the same command).
fn cwd_has_local_repo_path(cwd: &Path, name: &str, ctx: &MatchContext) -> bool {
    let p1 = cwd.join(name);
    let p2 = cwd.join(format!("{name}.git"));
    let p3 = p1.join(".git");
    if std::fs::symlink_metadata(&p1).is_ok()
        || std::fs::symlink_metadata(&p2).is_ok()
        || std::fs::symlink_metadata(&p3).is_ok()
    {
        return true;
    }
    let norm_p1 = normalize_path(&p1);
    let norm_p2 = normalize_path(&p2);
    ctx.created_links
        .iter()
        .any(|l| l == &norm_p1 || l == &norm_p2)
}

/// H11 + L1: Returns true iff `remote` is a plain remote name (`[A-Za-z0-9_-]+`) AND, whenever
/// `ctx.run_root` exists on disk, `[remote "<remote>"]` is configured in the run repo's
/// `.git/config`, has no local/file:///`ext::` effective URL, and no local `<remote>`,
/// `<remote>.git`, or `<remote>/.git` exists from `cwd`.
fn is_verified_configured_git_remote(remote: &str, ctx: &MatchContext) -> bool {
    is_verified_configured_git_remote_for(remote, true, ctx)
}

fn is_verified_configured_git_remote_for(remote: &str, is_push: bool, ctx: &MatchContext) -> bool {
    if !is_plain_git_remote_name(remote) {
        return false;
    }
    let Some(run_root) = ctx.run_root.as_deref() else {
        return true;
    };
    if !run_root.exists() {
        // Pure synthetic unit-test paths (e.g. `/workspace/worktrees/run-1`) fall back to the
        // syntactic plain-remote check.
        return true;
    }
    let cwd = ctx.cwd.as_deref().unwrap_or(run_root);
    if cwd_has_local_repo_path(cwd, remote, ctx) {
        return false;
    }
    let Some(repo) = resolve_git_repo_for_dir(run_root, ctx) else {
        return false;
    };
    let cfg = load_repo_git_config_remotes(&repo, ctx);
    if !cfg.remotes.contains_key(remote) {
        return false;
    }
    evaluate_configured_remote_url_risk(&repo, Some(remote), is_push, &[], ctx)
        == RemoteUrlRisk::SafeNetwork
}

/// M9 + M10 + H19: Byte-safe, fail-closed pure-Rust parser of `.git/index` (v2/v3/v4, capped at
/// 32 MiB / 200k entries, charged to `walk_started` 150 ms budget, cached per `git_dir`).
/// Used ONLY for `git diff --cached`/`--staged` and H19 `git push`.
fn repo_index_check_sensitive(repo: &GitRepoInfo, ctx: &MatchContext) -> IndexCheckOutcome {
    if let Some(cached) = ctx
        .eval_state
        .lock()
        .ok()
        .and_then(|s| s.git_index_check_cache.get(&repo.git_dir).copied())
    {
        return cached;
    }
    let walk_started = ctx
        .eval_state
        .lock()
        .ok()
        .map(|mut s| *s.walk_started.get_or_insert_with(std::time::Instant::now))
        .unwrap_or_else(std::time::Instant::now);
    let outcome = scan_git_index_for_sensitive_paths(&repo.git_dir.join("index"), walk_started);
    if let Ok(mut s) = ctx.eval_state.lock() {
        s.git_index_check_cache
            .insert(repo.git_dir.clone(), outcome);
    }
    outcome
}

fn scan_git_index_for_sensitive_paths(
    index_path: &Path,
    walk_started: std::time::Instant,
) -> IndexCheckOutcome {
    const MAX_INDEX_BYTES: u64 = 32 * 1024 * 1024;
    const MAX_INDEX_ENTRIES: u32 = 200_000;

    if walk_started.elapsed().as_millis() >= MAX_WALK_DURATION_MS {
        return IndexCheckOutcome::MayContainSensitive;
    }

    // Fresh `git init` has no `.git/index` yet -> Clean. Any other I/O error fails closed.
    let meta = match std::fs::metadata(index_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return IndexCheckOutcome::Clean,
        Err(_) => return IndexCheckOutcome::MayContainSensitive,
    };
    if !meta.is_file() || meta.len() < 12 || meta.len() > MAX_INDEX_BYTES {
        return IndexCheckOutcome::MayContainSensitive;
    }
    let Ok(data) = std::fs::read(index_path) else {
        return IndexCheckOutcome::MayContainSensitive;
    };
    if data.len() < 12 || &data[0..4] != b"DIRC" {
        return IndexCheckOutcome::MayContainSensitive;
    }
    let version = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    if !(2..=4).contains(&version) {
        return IndexCheckOutcome::MayContainSensitive;
    }
    let count = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
    if count > MAX_INDEX_ENTRIES {
        return IndexCheckOutcome::MayContainSensitive;
    }
    let mut offset = 12usize;
    // M9: Store previous path as raw bytes (`Vec<u8>`) so v4 prefix-compression never slices a
    // UTF-8 `&str` mid-codepoint on multi-byte filenames (e.g. `è` + `é` sharing `0xC3`).
    let mut prev_path: Vec<u8> = Vec::new();

    for entry_idx in 0..count {
        if (entry_idx & 255) == 0 && walk_started.elapsed().as_millis() >= MAX_WALK_DURATION_MS {
            return IndexCheckOutcome::MayContainSensitive;
        }
        let Some(fixed_end) = offset.checked_add(62) else {
            return IndexCheckOutcome::MayContainSensitive;
        };
        if fixed_end > data.len() {
            return IndexCheckOutcome::MayContainSensitive;
        }
        let entry_start = offset;
        let mode = u32::from_be_bytes([
            data[offset + 24],
            data[offset + 25],
            data[offset + 26],
            data[offset + 27],
        ]);
        // M10: Sparse directory entry (mode `0o040000`) may hide sensitive files inside -> fail closed.
        if (mode & 0o170000) == 0o040000 {
            return IndexCheckOutcome::MayContainSensitive;
        }
        let flags = u16::from_be_bytes([data[offset + 60], data[offset + 61]]);
        offset = fixed_end;
        if version >= 3 && (flags & 0x4000) != 0 {
            let Some(ext_flag_end) = offset.checked_add(2) else {
                return IndexCheckOutcome::MayContainSensitive;
            };
            if ext_flag_end > data.len() {
                return IndexCheckOutcome::MayContainSensitive;
            }
            offset = ext_flag_end;
        }

        if version == 4 {
            // Decode git varint `strip_len` using checked arithmetic.
            let mut strip_len: usize = 0;
            let mut first = true;
            loop {
                if offset >= data.len() {
                    return IndexCheckOutcome::MayContainSensitive;
                }
                let b = data[offset];
                offset += 1;
                if first {
                    strip_len = usize::from(b & 0x7f);
                    first = false;
                } else {
                    let Some(inc) = strip_len.checked_add(1) else {
                        return IndexCheckOutcome::MayContainSensitive;
                    };
                    let Some(shifted) = inc.checked_shl(7) else {
                        return IndexCheckOutcome::MayContainSensitive;
                    };
                    strip_len = shifted | usize::from(b & 0x7f);
                }
                if (b & 0x80) == 0 {
                    break;
                }
            }
            if strip_len > prev_path.len() {
                return IndexCheckOutcome::MayContainSensitive;
            }
            let Some(nul_rel) = data[offset..].iter().position(|&b| b == 0) else {
                return IndexCheckOutcome::MayContainSensitive;
            };
            let suffix = &data[offset..offset + nul_rel];
            offset += nul_rel + 1;
            let keep = prev_path.len() - strip_len;
            let Some(new_len) = keep.checked_add(suffix.len()) else {
                return IndexCheckOutcome::MayContainSensitive;
            };
            let mut full_bytes = Vec::with_capacity(new_len);
            full_bytes.extend_from_slice(&prev_path[..keep]);
            full_bytes.extend_from_slice(suffix);
            prev_path = full_bytes;
            let path_lossy = String::from_utf8_lossy(&prev_path);
            if is_sensitive_file_path(Path::new(path_lossy.as_ref())) {
                return IndexCheckOutcome::MayContainSensitive;
            }
        } else {
            let Some(nul_rel) = data[offset..].iter().position(|&b| b == 0) else {
                return IndexCheckOutcome::MayContainSensitive;
            };
            let path_bytes = &data[offset..offset + nul_rel];
            offset += nul_rel + 1;
            let entry_len = offset - entry_start;
            let pad = (8 - (entry_len % 8)) % 8;
            let Some(next_offset) = offset.checked_add(pad) else {
                return IndexCheckOutcome::MayContainSensitive;
            };
            if next_offset > data.len() || !data[offset..next_offset].iter().all(|&b| b == 0) {
                return IndexCheckOutcome::MayContainSensitive;
            }
            offset = next_offset;
            let path_lossy = String::from_utf8_lossy(path_bytes);
            if is_sensitive_file_path(Path::new(path_lossy.as_ref())) {
                return IndexCheckOutcome::MayContainSensitive;
            }
        }
    }

    // M10: Validate trailing index extensions and the 20-byte SHA-1 checksum.
    // Fail closed on split-index (`link`), sparse-index (`sdir`), unknown extensions, or truncation.
    if data.len() < 20 || offset > data.len() - 20 {
        return IndexCheckOutcome::MayContainSensitive;
    }
    let ext_limit = data.len() - 20;
    while offset < ext_limit {
        if walk_started.elapsed().as_millis() >= MAX_WALK_DURATION_MS {
            return IndexCheckOutcome::MayContainSensitive;
        }
        let Some(hdr_end) = offset.checked_add(8) else {
            return IndexCheckOutcome::MayContainSensitive;
        };
        if hdr_end > ext_limit {
            return IndexCheckOutcome::MayContainSensitive;
        }
        let sig = &data[offset..offset + 4];
        let ext_len = u32::from_be_bytes([
            data[offset + 4],
            data[offset + 5],
            data[offset + 6],
            data[offset + 7],
        ]) as usize;
        offset = hdr_end;
        let Some(ext_end) = offset.checked_add(ext_len) else {
            return IndexCheckOutcome::MayContainSensitive;
        };
        if ext_end > ext_limit {
            return IndexCheckOutcome::MayContainSensitive;
        }
        if !matches!(
            sig,
            b"TREE" | b"REUC" | b"UNTR" | b"FSMN" | b"EOIE" | b"IEOT"
        ) {
            return IndexCheckOutcome::MayContainSensitive;
        }
        offset = ext_end;
    }
    if offset != ext_limit {
        return IndexCheckOutcome::MayContainSensitive;
    }
    IndexCheckOutcome::Clean
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitContentPolicy {
    /// Verified summary/metadata-only form — stays low without reading `.git/index`.
    AllowLow,
    /// Work-tree / staged content diff (`git diff [paths]`, `git diff --cached`/`--staged`,
    /// `git status -v`/`-vv`, `git commit -v`/`--verbose`/`--dry-run` with `-v`) — stays low
    /// only when `.git/index` checks `Clean` (no shared-list sensitive file, no fail-closed).
    RequireCleanIndex,
    /// May print arbitrary history, blob, or stash content, or carries a non-allowlisted option —
    /// always floors at `shell.run` (85).
    Floor85,
}

/// H27: Allowlist of git config keys safe to read at default/global scope (level 1).
/// Excludes `remote.<name>.url` (may contain embedded credentials in global config; allowed at 1
/// only with `--local`), and keeps `core.{sshCommand,askPass,hooksPath,fsmonitor}` conservative
/// at 85.
fn is_safe_global_git_config_read_key(key: &str) -> bool {
    let k = key.trim().to_ascii_lowercase();
    if matches!(
        k.as_str(),
        "user.name"
            | "user.email"
            | "user.signingkey"
            | "init.defaultbranch"
            | "pull.rebase"
            | "push.default"
            | "diff.tool"
            | "diff.guitool"
            | "diff.algorithm"
            | "merge.tool"
            | "merge.guitool"
            | "merge.conflictstyle"
            | "merge.ff"
    ) {
        return true;
    }
    if k.starts_with("core.") {
        return !matches!(
            k.as_str(),
            "core.sshcommand" | "core.askpass" | "core.hookspath" | "core.fsmonitor"
        );
    }
    if k.starts_with("color.") && k.len() > "color.".len() {
        return true;
    }
    if let Some(rest) = k.strip_prefix("branch.") {
        if let Some(mid) = rest
            .strip_suffix(".remote")
            .or_else(|| rest.strip_suffix(".merge"))
        {
            return !mid.is_empty();
        }
    }
    if let Some(rest) = k.strip_prefix("remote.") {
        if let Some(mid) = rest.strip_suffix(".fetch") {
            return !mid.is_empty();
        }
    }
    false
}

/// Extracts all positional operands (both before and after `--`) from a `git diff` invocation,
/// skipping space-separated option values (`--output <file>`, `-O <file>`, etc.).
fn extract_git_diff_operands(argv: &[String]) -> Vec<&str> {
    let mut ops = Vec::new();
    let mut after_dd = false;
    let mut skip_next = false;
    for arg in argv.iter().skip(2) {
        if skip_next {
            skip_next = false;
            continue;
        }
        let a = arg.as_str();
        if !after_dd && a == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd && a.starts_with('-') && a != "-" {
            if matches!(a, "-O" | "-S" | "-G" | "--output") {
                skip_next = true;
            }
            continue;
        }
        ops.push(a);
    }
    ops
}

/// L10: Matches `--global` / `--system` and unique unambiguous git parse-options prefixes
/// (`--gl`, `--glo`, `--glob`, `--globa`, `--sy`, `--sys`, `--syst`, `--syste`).
fn is_git_config_global_or_system_flag(a: &str) -> bool {
    a.len() >= 4 && ("--global".starts_with(a) || "--system".starts_with(a))
}

/// H28: Checks purely lexically (matching git's `setup.c` / `builtin/diff.c`) whether `raw_operand`
/// climbs above `repo_root` via `..` from `eff_cwd`, even if later components lead back inside the
/// repo (e.g. `../run-1`, `./../run-1`, `-C src ../../run-1`).
fn path_climbs_above_root(
    eff_cwd: &Path,
    raw_operand: &str,
    repo_root: &Path,
    ctx: &MatchContext,
) -> bool {
    if path_exceeds_shape_bounds(raw_operand) {
        return true;
    }
    let norm_root = normalize_path(repo_root);
    let canon_root = ctx.cached_canonicalize(repo_root);
    let op_path = Path::new(raw_operand);

    if op_path.is_absolute() {
        let rel = op_path.strip_prefix(&norm_root).ok().or_else(|| {
            canon_root
                .as_deref()
                .and_then(|cr| op_path.strip_prefix(cr).ok())
        });
        let Some(rel) = rel else {
            return true;
        };
        let mut depth: usize = 0;
        for comp in rel.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(_) => depth += 1,
                Component::ParentDir => {
                    if depth == 0 {
                        return true;
                    }
                    depth -= 1;
                }
                Component::RootDir | Component::Prefix(_) => return true,
            }
        }
        return false;
    }

    let norm_cwd = normalize_path(eff_cwd);
    let cwd_rel = norm_cwd
        .strip_prefix(&norm_root)
        .ok()
        .or_else(|| {
            canon_root
                .as_deref()
                .and_then(|cr| norm_cwd.strip_prefix(cr).ok())
        })
        .or_else(|| {
            ctx.cached_canonicalize(eff_cwd).and_then(|cc| {
                canon_root
                    .as_deref()
                    .and_then(|cr| cc.strip_prefix(cr).ok().map(Path::to_path_buf))
                    .map(|_| Path::new("")) // handled below via owned depth
            })
        });

    let start_depth: usize = if let Some(rel) = cwd_rel {
        // Recompute depth accurately when canonical fallback matched.
        if let Ok(r) = norm_cwd.strip_prefix(&norm_root) {
            r.components()
                .filter(|c| matches!(c, Component::Normal(_)))
                .count()
        } else if let Some(r) = canon_root
            .as_deref()
            .and_then(|cr| norm_cwd.strip_prefix(cr).ok())
        {
            r.components()
                .filter(|c| matches!(c, Component::Normal(_)))
                .count()
        } else if let (Some(cc), Some(cr)) =
            (ctx.cached_canonicalize(eff_cwd), canon_root.as_deref())
        {
            cc.strip_prefix(cr)
                .map(|r| {
                    r.components()
                        .filter(|c| matches!(c, Component::Normal(_)))
                        .count()
                })
                .unwrap_or(0)
        } else {
            rel.components()
                .filter(|c| matches!(c, Component::Normal(_)))
                .count()
        }
    } else {
        // `eff_cwd` is already outside `repo_root`.
        return true;
    };

    let mut depth = start_depth;
    for comp in op_path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(_) => depth += 1,
            Component::ParentDir => {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
            Component::RootDir | Component::Prefix(_) => return true,
        }
    }
    false
}

/// H26 + H28: Returns true when `git diff` runs in `--no-index` mode — either explicitly via
/// `--no-index` OR implicitly per git's `builtin/diff.c` rule (exactly two path operands, counting
/// both before and after `--`, and either operand resolves outside OR lexically climbs above the
/// repo work tree, or `cwd` is outside a git repository).
fn git_diff_is_effective_no_index(argv: &[String], ctx: &MatchContext) -> bool {
    if argv.get(1).map(String::as_str) != Some("diff") {
        return false;
    }
    if argv
        .iter()
        .skip(2)
        .take_while(|a| a.as_str() != "--")
        .any(|a| a == "--no-index")
    {
        return true;
    }
    let ops = extract_git_diff_operands(argv);
    if ops.len() != 2 {
        return false;
    }
    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    let repo_root = ctx.run_root.as_deref().or(ctx.project_root.as_deref());
    for op in &ops {
        if let (Some(c), Some(rr)) = (cwd, repo_root) {
            if path_climbs_above_root(c, op, rr, ctx) {
                return true;
            }
        }
        for r in resolve_logical_paths_ctx(op, cwd, ctx) {
            if r.unplaceable || infer_path_scope(&r, ctx) != Some("run") {
                return true;
            }
        }
    }
    if let Some(run_root) = ctx.run_root.as_deref() {
        if run_root.exists() {
            let eff_dir = ctx.cwd.as_deref().unwrap_or(run_root);
            if resolve_git_repo_for_dir(eff_dir, ctx).is_none() {
                return true;
            }
        }
    }
    false
}

/// Returns true iff `rev` is strictly `HEAD`-relative (`HEAD`, `@`, `HEAD~N`, `HEAD^...`,
/// `@~N`, `@^...`) with no `:`, `..`, `/`, or `^{...}` dereference that could name a blob/tag/sha.
fn is_head_relative_rev(rev: &str) -> bool {
    let rest = if let Some(r) = rev.strip_prefix("HEAD") {
        r
    } else if let Some(r) = rev.strip_prefix('@') {
        r
    } else {
        return false;
    };
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'~' | b'^' => {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            _ => return false,
        }
    }
    true
}

/// Explicit option arity matching git's own argument parser (`revision.c`, `diff.c`,
/// `builtin/blame.c`, `builtin/stash.c`) so an option never swallows a following flag or revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitOptArity {
    /// Complete flag with no argument (e.g. `--oneline`, `--pretty`, `--stat`, `-s`, `--follow`).
    Flag,
    /// Value MUST be attached in the same token — never consumes the next argv element
    /// (e.g. `--pretty=<fmt>`, `--format=<fmt>`, `--abbrev=<n>`, `-C[<n>]`, `-M[<n>]`).
    AttachedOnly,
    /// Value may be attached (`--author=x`, `-n5`, `-L1,5`) or the next separate argv element
    /// (`--author x`, `-n 5`, `-L 1,5`, `--date short`).
    SeparateOrAttached,
}

/// Returns true iff `arg` looks like a git revision (4-40 hex SHA, `HEAD`-like, range/object spec,
/// or a loose or packed ref in the repo).
fn is_revision_like_or_ref(arg: &str, repo: Option<&GitRepoInfo>, ctx: &MatchContext) -> bool {
    if arg.is_empty()
        || arg.contains("..")
        || arg.contains(':')
        || arg.contains("@{")
        || is_head_relative_rev(arg)
        || matches!(
            arg,
            "FETCH_HEAD" | "ORIG_HEAD" | "MERGE_HEAD" | "CHERRY_PICK_HEAD" | "REVERT_HEAD"
        )
    {
        return true;
    }
    if (4..=40).contains(&arg.len()) && arg.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    if let Some(r) = repo {
        for ns in ["heads", "tags", "remotes"] {
            if r.common_dir.join("refs").join(ns).join(arg).exists() {
                return true;
            }
        }
        match load_repo_packed_refs(r, ctx) {
            Some(refs) => {
                if refs.contains(arg) {
                    return true;
                }
            }
            // Fail closed if `packed-refs` could not be read or exceeded the size cap.
            None => return true,
        }
    }
    false
}

/// H25: Returns true iff `arg` names an existing file or directory in the work tree AND is NOT
/// a valid-looking revision (4-40 hex SHA, `HEAD`-like, or loose/packed ref). Only called when
/// `--` is NOT present (when `--` is present, git treats every pre-`--` positional as a revision).
fn is_unambiguous_existing_worktree_path(arg: &str, ctx: &MatchContext) -> bool {
    let Some(run_root) = ctx.run_root.as_deref() else {
        return false;
    };
    if !run_root.exists() {
        return false;
    }
    let base = ctx.cwd.as_deref().unwrap_or(run_root);
    let repo = resolve_git_repo_for_dir(base, ctx);
    if is_revision_like_or_ref(arg, repo.as_ref(), ctx) {
        return false;
    }
    let candidate = if Path::new(arg).is_absolute() {
        PathBuf::from(arg)
    } else {
        base.join(arg)
    };
    std::fs::symlink_metadata(&candidate).is_ok()
}

/// Explicit option arity table for `git log` (H22 + `--follow`).
fn classify_git_log_option(a: &str) -> Option<(GitOptArity, bool)> {
    // Returns `(arity, takes_next_arg)` where `takes_next_arg` is true iff a separate next token
    // must be consumed.
    if a == "-n"
        || matches!(
            a,
            "--max-count" | "--author" | "--since" | "--until" | "--after" | "--before" | "--date"
        )
    {
        return Some((GitOptArity::SeparateOrAttached, true));
    }
    if let Some(rest) = a.strip_prefix("-n") {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Some((GitOptArity::SeparateOrAttached, false));
        }
        return None;
    }
    if a.starts_with("--max-count=")
        || a.starts_with("--author=")
        || a.starts_with("--since=")
        || a.starts_with("--until=")
        || a.starts_with("--after=")
        || a.starts_with("--before=")
        || a.starts_with("--date=")
    {
        return Some((GitOptArity::SeparateOrAttached, false));
    }
    if a.starts_with("--pretty=")
        || a.starts_with("--format=")
        || a.starts_with("--decorate=")
        || a.starts_with("--branches=")
        || a.starts_with("--stat=")
        || a.starts_with("--color=")
    {
        return Some((GitOptArity::AttachedOnly, false));
    }
    if (a.len() >= 2 && a.starts_with('-') && a[1..].bytes().all(|b| b.is_ascii_digit()))
        || matches!(
            a,
            "-s" | "--no-patch"
                | "--oneline"
                | "--pretty"
                | "--graph"
                | "--decorate"
                | "--no-decorate"
                | "--all"
                | "--branches"
                | "--stat"
                | "--name-only"
                | "--name-status"
                | "--shortstat"
                | "--numstat"
                | "--no-merges"
                | "--first-parent"
                | "--reverse"
                | "--follow"
                | "--no-follow"
                | "-g"
                | "--walk-reflogs"
                | "--color"
                | "--no-color"
                | "--abbrev-commit"
                | "--no-abbrev-commit"
                | "--help"
        )
    {
        return Some((GitOptArity::Flag, false));
    }
    None
}

/// Explicit option arity table for `git show` (H22). Returns `(arity, is_summary_flag)`.
fn classify_git_show_option(a: &str) -> Option<(GitOptArity, bool)> {
    if matches!(
        a,
        "--stat"
            | "--name-only"
            | "--name-status"
            | "--shortstat"
            | "--numstat"
            | "-s"
            | "--no-patch"
    ) {
        return Some((GitOptArity::Flag, true));
    }
    if a.starts_with("--stat=") {
        return Some((GitOptArity::AttachedOnly, true));
    }
    if a.starts_with("--pretty=") || a.starts_with("--format=") || a.starts_with("--color=") {
        return Some((GitOptArity::AttachedOnly, false));
    }
    if matches!(
        a,
        "--oneline"
            | "--pretty"
            | "--color"
            | "--no-color"
            | "--abbrev-commit"
            | "--no-abbrev-commit"
            | "--no-notes"
            | "--help"
    ) {
        return Some((GitOptArity::Flag, false));
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitDiffOptKind {
    Summary,
    Shared,
    ContentDisplay,
}

/// Explicit option arity table for `git diff` (H24: `--check` is ContentDisplay, never Summary).
fn classify_git_diff_option(a: &str) -> Option<(GitOptArity, bool, GitDiffOptKind)> {
    if matches!(
        a,
        "--stat" | "--name-only" | "--name-status" | "--shortstat" | "--numstat"
    ) {
        return Some((GitOptArity::Flag, false, GitDiffOptKind::Summary));
    }
    if a.starts_with("--stat=") {
        return Some((GitOptArity::AttachedOnly, false, GitDiffOptKind::Summary));
    }
    if matches!(
        a,
        "--cached"
            | "--staged"
            | "--color"
            | "--no-color"
            | "--quiet"
            | "-q"
            | "--exit-code"
            | "--no-ext-diff"
            | "--no-textconv"
            | "--no-renames"
            | "--ignore-space-change"
            | "--ignore-all-space"
            | "--ignore-blank-lines"
            | "-w"
            | "-b"
            | "-B"
            | "--relative"
            | "--no-prefix"
            | "--merge-base"
            | "--no-patch"
            | "-s"
            | "--help"
    ) {
        return Some((GitOptArity::Flag, false, GitDiffOptKind::Shared));
    }
    if a.starts_with("--color=") || a.starts_with("--relative=") {
        return Some((GitOptArity::AttachedOnly, false, GitDiffOptKind::Shared));
    }
    if matches!(
        a,
        "--check" | "--color-words" | "--word-diff" | "--minimal" | "--patience" | "--histogram"
    ) {
        return Some((GitOptArity::Flag, false, GitDiffOptKind::ContentDisplay));
    }
    if a.starts_with("--color-words=") || a.starts_with("--word-diff=") {
        return Some((
            GitOptArity::AttachedOnly,
            false,
            GitDiffOptKind::ContentDisplay,
        ));
    }
    if a == "--output" {
        return Some((
            GitOptArity::SeparateOrAttached,
            true,
            GitDiffOptKind::ContentDisplay,
        ));
    }
    if a.starts_with("--output=") {
        return Some((
            GitOptArity::SeparateOrAttached,
            false,
            GitDiffOptKind::ContentDisplay,
        ));
    }
    None
}

/// Explicit option arity table for `git blame` (H23).
/// - Flag: `-l`, `-t`, `-s`, `-e`, `-w`, `-f`, `-n`, `-p`, `--porcelain`, `--line-porcelain`,
///   `-c`, `--root`, `--show-stats`, `--show-email`, `--show-name`, `--show-number`, `--help`
/// - AttachedOnly: `-C[<n>]`, `-M[<n>]`, `--abbrev=<n>` (NEVER consumes next token!)
/// - SeparateOrAttached: `-L <range>` / `-L<range>`, `--date <fmt>` / `--date=<fmt>`
fn classify_git_blame_option(a: &str) -> Option<(GitOptArity, bool)> {
    if matches!(a, "-L" | "--date") {
        return Some((GitOptArity::SeparateOrAttached, true));
    }
    if (a.starts_with("-L") && a.len() > 2) || a.starts_with("--date=") {
        return Some((GitOptArity::SeparateOrAttached, false));
    }
    if let Some(rest) = a.strip_prefix("-C").or_else(|| a.strip_prefix("-M")) {
        if rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit()) {
            return Some((GitOptArity::AttachedOnly, false));
        }
        return None;
    }
    if let Some(rest) = a.strip_prefix("--abbrev=") {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Some((GitOptArity::AttachedOnly, false));
        }
        return None;
    }
    if matches!(
        a,
        "-l" | "-t"
            | "-s"
            | "-e"
            | "-w"
            | "-f"
            | "-n"
            | "-p"
            | "-c"
            | "--porcelain"
            | "--line-porcelain"
            | "--root"
            | "--show-stats"
            | "--show-email"
            | "--show-name"
            | "--show-number"
            | "--help"
    ) {
        return Some((GitOptArity::Flag, false));
    }
    // Single-token clusters of allowed boolean short flags (e.g. `-wn`, `-se`).
    if a.starts_with('-')
        && !a.starts_with("--")
        && a.len() > 2
        && a[1..].bytes().all(|b| {
            matches!(
                b,
                b'l' | b't' | b's' | b'e' | b'w' | b'f' | b'n' | b'p' | b'c'
            )
        })
    {
        return Some((GitOptArity::Flag, false));
    }
    None
}

/// Used by `git_subcommand_options_allowlisted` for `git blame` so both option checkers share
/// the exact same H23 arity table.
fn git_blame_options_allowlisted(args: &[String]) -> bool {
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            return true;
        }
        if !a.starts_with('-') || a == "-" {
            i += 1;
            continue;
        }
        let Some((_, takes_next)) = classify_git_blame_option(a) else {
            return false;
        };
        if takes_next {
            if i + 1 >= args.len() {
                return false;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    true
}

/// Explicit option arity table for `git stash list` (H22).
fn classify_git_stash_list_option(a: &str) -> Option<GitOptArity> {
    if matches!(
        a,
        "--oneline" | "--pretty" | "--color" | "--no-color" | "--help"
    ) {
        return Some(GitOptArity::Flag);
    }
    if a.starts_with("--pretty=") || a.starts_with("--format=") || a.starts_with("--color=") {
        return Some(GitOptArity::AttachedOnly);
    }
    None
}

/// Explicit option arity table for `git stash show`. Returns `(arity, is_summary_flag)`.
fn classify_git_stash_show_option(a: &str) -> Option<(GitOptArity, bool)> {
    if matches!(a, "--stat" | "--name-only") {
        return Some((GitOptArity::Flag, true));
    }
    if a.starts_with("--stat=") {
        return Some((GitOptArity::AttachedOnly, true));
    }
    if matches!(a, "--color" | "--no-color" | "--help") {
        return Some((GitOptArity::Flag, false));
    }
    if a.starts_with("--color=") {
        return Some((GitOptArity::AttachedOnly, false));
    }
    None
}

/// H20 + H21 + H22 + H23 + H24 + H25: Strict per-subcommand explicit-arity allowlist for git
/// commands that can print file content. Every option or form outside these tables -> `Floor85`.
fn classify_git_content_policy(argv: &[String], ctx: &MatchContext) -> GitContentPolicy {
    match argv.get(1).map(String::as_str) {
        // Commands that can always print file/object/patch content -> always 85.
        Some(
            "diff-tree" | "diff-index" | "diff-files" | "whatchanged" | "range-diff"
            | "format-patch" | "cat-file" | "archive" | "bundle" | "notes" | "grep",
        ) => GitContentPolicy::Floor85,

        // `git log`: strict explicit-arity allowlist (H22: bare `--pretty` is Flag, bare `--format` -> 85;
        // `--follow` allowed; no `--raw`, `-U`/`--unified`, `-p`/`--patch`, `--binary`, `-W`, `-S`, `-G`, `-L`).
        Some("log") => {
            let args: Vec<&str> = argv
                .iter()
                .skip(2)
                .take_while(|a| a.as_str() != "--")
                .map(String::as_str)
                .collect();
            let mut i = 0usize;
            while i < args.len() {
                let a = args[i];
                if !a.starts_with('-') {
                    // Commit revision / range positional (git log refuses non-commits).
                    i += 1;
                    continue;
                }
                let Some((_, takes_next)) = classify_git_log_option(a) else {
                    return GitContentPolicy::Floor85;
                };
                if takes_next {
                    if i + 1 >= args.len() {
                        return GitContentPolicy::Floor85;
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            GitContentPolicy::AllowLow
        }

        // `git reflog` / `git reflog show`: metadata-only reflog inspection using the same strict
        // `git log` option allowlist (no `-p`/`-U`/`--raw`; mutating subcommands `expire`/`delete`/
        // `drop` floor at 85).
        Some("reflog") => {
            let mut rest = argv
                .iter()
                .skip(2)
                .take_while(|a| a.as_str() != "--")
                .map(String::as_str)
                .peekable();
            if let Some(&first) = rest.peek() {
                if first == "show" {
                    rest.next();
                } else if matches!(first, "expire" | "delete" | "drop" | "exists") {
                    return GitContentPolicy::Floor85;
                }
            }
            let args: Vec<&str> = rest.collect();
            let mut i = 0usize;
            while i < args.len() {
                let a = args[i];
                if !a.starts_with('-') {
                    if a.contains(':') {
                        return GitContentPolicy::Floor85;
                    }
                    i += 1;
                    continue;
                }
                let Some((_, takes_next)) = classify_git_log_option(a) else {
                    return GitContentPolicy::Floor85;
                };
                if takes_next {
                    if i + 1 >= args.len() {
                        return GitContentPolicy::Floor85;
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            GitContentPolicy::AllowLow
        }

        // `git show`: strict explicit-arity allowlist — MUST include an explicit diff-suppressing
        // summary flag, bare `--pretty` is Flag, bare `--format` -> 85, and every revision positional
        // before `--` MUST be `HEAD`-relative (`HEAD`, `@`, `HEAD~N`, `HEAD^...`) or omitted.
        Some("show") => {
            let args: Vec<&str> = argv
                .iter()
                .skip(2)
                .take_while(|a| a.as_str() != "--")
                .map(String::as_str)
                .collect();
            let mut has_summary_flag = false;
            for a in args {
                if !a.starts_with('-') {
                    if !is_head_relative_rev(a) {
                        return GitContentPolicy::Floor85;
                    }
                    continue;
                }
                let Some((_, is_summary)) = classify_git_show_option(a) else {
                    return GitContentPolicy::Floor85;
                };
                if is_summary {
                    has_summary_flag = true;
                }
            }
            if has_summary_flag {
                GitContentPolicy::AllowLow
            } else {
                GitContentPolicy::Floor85
            }
        }

        // `git diff`:
        // - H24: `--check` is ContentDisplay (NOT summary-only; gated by index check for work tree,
        //   85 with any revision, and excluded from `--no-index`).
        // - H25: when `--` is present, EVERY positional before `--` is a revision (never disambiguated
        //   as a worktree path). Without `--`, a positional is treated as a path ONLY if it exists on
        //   disk and is not a valid-looking revision (4-40 hex SHA, HEAD-like, loose or packed ref).
        // - Summary-only (`--stat`/`--name-only`/`--name-status`/`--shortstat`/`--numstat`) allows
        //   any revision or range without `:` (e.g. `git diff --stat origin/main...HEAD` -> 1).
        Some("diff") => {
            let saw_dd = argv.iter().skip(2).any(|a| a == "--");
            let args: Vec<&str> = argv
                .iter()
                .skip(2)
                .take_while(|a| a.as_str() != "--")
                .map(String::as_str)
                .collect();

            let explicit_no_index = args.contains(&"--no-index");
            if explicit_no_index {
                for a in &args {
                    if !a.starts_with('-') {
                        continue;
                    }
                    if matches!(
                        *a,
                        "--no-index"
                            | "--stat"
                            | "--name-only"
                            | "--name-status"
                            | "--shortstat"
                            | "--numstat"
                            | "--color"
                            | "--no-color"
                            | "--quiet"
                            | "-q"
                            | "--exit-code"
                            | "--no-ext-diff"
                            | "--no-textconv"
                            | "--no-prefix"
                            | "--ignore-space-change"
                            | "--ignore-all-space"
                            | "--ignore-blank-lines"
                            | "-w"
                            | "-b"
                            | "-B"
                            | "--help"
                    ) || a.starts_with("--stat=")
                        || a.starts_with("--color=")
                    {
                        continue;
                    }
                    return GitContentPolicy::Floor85;
                }
                return GitContentPolicy::AllowLow;
            }
            // H26: Implicit `--no-index` (two operands with at least one outside the work tree,
            // or cwd outside a git repo) always floors at 85 (and outside/secret operands elevate
            // further to 90/101 via direct-read and recursive walk checks).
            if git_diff_is_effective_no_index(argv, ctx) {
                return GitContentPolicy::Floor85;
            }

            let walk_started = ctx
                .eval_state
                .lock()
                .ok()
                .map(|mut s| *s.walk_started.get_or_insert_with(std::time::Instant::now))
                .unwrap_or_else(std::time::Instant::now);

            let mut has_summary_flag = false;
            let mut has_content_display_flag = false;
            let mut has_any_revision = false;
            let mut has_colon_revision = false;
            let mut i = 0usize;
            while i < args.len() {
                if (i & 63) == 0 && walk_started.elapsed().as_millis() >= MAX_WALK_DURATION_MS {
                    return GitContentPolicy::Floor85;
                }
                let a = args[i];
                if !a.starts_with('-') {
                    if !saw_dd && is_unambiguous_existing_worktree_path(a, ctx) {
                        i += 1;
                        continue;
                    }
                    has_any_revision = true;
                    if a.contains(':') {
                        has_colon_revision = true;
                    }
                    i += 1;
                    continue;
                }
                let Some((_, takes_next, kind)) = classify_git_diff_option(a) else {
                    return GitContentPolicy::Floor85;
                };
                match kind {
                    GitDiffOptKind::Summary => has_summary_flag = true,
                    GitDiffOptKind::Shared => {}
                    GitDiffOptKind::ContentDisplay => has_content_display_flag = true,
                }
                if takes_next {
                    if i + 1 >= args.len() {
                        return GitContentPolicy::Floor85;
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }

            if has_summary_flag && !has_content_display_flag {
                if has_colon_revision {
                    GitContentPolicy::Floor85
                } else {
                    GitContentPolicy::AllowLow
                }
            } else if !has_any_revision {
                GitContentPolicy::RequireCleanIndex
            } else {
                GitContentPolicy::Floor85
            }
        }

        // `git status`: low without `-v`/`--verbose`; with `-v`/`-vv`/`--verbose` -> index check.
        Some("status") => {
            let has_verbose = argv
                .iter()
                .skip(2)
                .take_while(|a| a.as_str() != "--")
                .any(|a| {
                    a == "--verbose"
                        || (!a.starts_with("--")
                            && a.starts_with('-')
                            && short_flag_contains(a, 'v'))
                });
            if has_verbose {
                GitContentPolicy::RequireCleanIndex
            } else {
                GitContentPolicy::AllowLow
            }
        }

        // `git commit`: `-v`/`--verbose` (including `--dry-run` with `-v`) prints staged/worktree
        // diffs -> index check.
        Some("commit") => {
            let args: Vec<&str> = argv
                .iter()
                .skip(2)
                .take_while(|a| a.as_str() != "--")
                .map(String::as_str)
                .collect();
            let mut has_verbose = false;
            let mut i = 0usize;
            while i < args.len() {
                let a = args[i];
                if !a.starts_with('-') {
                    i += 1;
                    continue;
                }
                if matches!(
                    a,
                    "-m" | "-F"
                        | "-t"
                        | "-c"
                        | "-C"
                        | "--message"
                        | "--file"
                        | "--template"
                        | "--author"
                        | "--date"
                        | "--cleanup"
                        | "--trailer"
                        | "--fixup"
                        | "--squash"
                        | "--reuse-message"
                        | "--reedit-message"
                ) {
                    i += 2;
                    continue;
                }
                if a == "--verbose" || (!a.starts_with("--") && short_flag_contains(a, 'v')) {
                    has_verbose = true;
                }
                i += 1;
            }
            if has_verbose {
                GitContentPolicy::RequireCleanIndex
            } else {
                GitContentPolicy::AllowLow
            }
        }

        // `git stash list` and `git stash show`: strict explicit-arity allowlists (H22).
        Some("stash") => match argv.get(2).map(String::as_str) {
            Some("list") => {
                let args: Vec<&str> = argv
                    .iter()
                    .skip(3)
                    .take_while(|a| a.as_str() != "--")
                    .map(String::as_str)
                    .collect();
                for a in args {
                    if !a.starts_with('-') || classify_git_stash_list_option(a).is_none() {
                        return GitContentPolicy::Floor85;
                    }
                }
                GitContentPolicy::AllowLow
            }
            Some("show") => {
                let args: Vec<&str> = argv
                    .iter()
                    .skip(3)
                    .take_while(|a| a.as_str() != "--")
                    .map(String::as_str)
                    .collect();
                let mut has_summary = false;
                let mut stash_ref_count = 0usize;
                for a in args {
                    if !a.starts_with('-') {
                        let is_stash_ref = a == "stash"
                            || (!a.is_empty() && a.bytes().all(|b| b.is_ascii_digit()))
                            || a.strip_prefix("stash@{")
                                .and_then(|r| r.strip_suffix('}'))
                                .is_some_and(|d| {
                                    !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())
                                });
                        if !is_stash_ref || stash_ref_count >= 1 {
                            return GitContentPolicy::Floor85;
                        }
                        stash_ref_count += 1;
                        continue;
                    }
                    let Some((_, is_summary)) = classify_git_stash_show_option(a) else {
                        return GitContentPolicy::Floor85;
                    };
                    if is_summary {
                        has_summary = true;
                    }
                }
                if has_summary {
                    GitContentPolicy::AllowLow
                } else {
                    GitContentPolicy::Floor85
                }
            }
            _ => GitContentPolicy::AllowLow,
        },

        // L7: `git restore --source=<rev>` / `-s <rev>` writes historical file contents from
        // arbitrary revisions into the work tree -> always floor at 85.
        Some("restore") => {
            for arg in argv.iter().skip(2) {
                let a = arg.as_str();
                if a == "--" {
                    break;
                }
                if a == "-s"
                    || a == "--source"
                    || a.starts_with("--source=")
                    || (a.starts_with('-') && !a.starts_with("--") && a[1..].contains('s'))
                {
                    return GitContentPolicy::Floor85;
                }
            }
            GitContentPolicy::AllowLow
        }

        // L7: `git checkout <rev> -- <paths>` (or `git checkout <rev> <path>` with 2+ pre-`--`
        // positionals) writes historical file contents from `<rev>` into the work tree -> floor 85.
        Some("checkout") => {
            let mut saw_dd = false;
            let mut pre_dd_positionals = 0usize;
            let mut i = 2usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if a == "--" {
                    saw_dd = true;
                    break;
                }
                if a.starts_with('-') {
                    if matches!(a, "-b" | "-B" | "--orphan" | "--conflict") {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                pre_dd_positionals += 1;
                i += 1;
            }
            if (saw_dd && pre_dd_positionals >= 1) || (!saw_dd && pre_dd_positionals >= 2) {
                GitContentPolicy::Floor85
            } else {
                GitContentPolicy::AllowLow
            }
        }

        // `git blame`: strict H23 explicit-arity allowlist. NO revision allowed; exactly one
        // positional which must be an unambiguous existing work-tree path (or `-- <path>`).
        Some("blame") => {
            let walk_started = ctx
                .eval_state
                .lock()
                .ok()
                .map(|mut s| *s.walk_started.get_or_insert_with(std::time::Instant::now))
                .unwrap_or_else(std::time::Instant::now);
            let mut saw_dd = false;
            let mut pre_dd_positionals: Vec<&str> = Vec::new();
            let mut post_dd_positionals: Vec<&str> = Vec::new();
            let mut i = 2usize;
            while i < argv.len() {
                if (i & 63) == 0 && walk_started.elapsed().as_millis() >= MAX_WALK_DURATION_MS {
                    return GitContentPolicy::Floor85;
                }
                let a = argv[i].as_str();
                if !saw_dd && a == "--" {
                    saw_dd = true;
                    i += 1;
                    continue;
                }
                if saw_dd {
                    post_dd_positionals.push(a);
                    i += 1;
                    continue;
                }
                if a.starts_with('-') && a != "-" {
                    let Some((_, takes_next)) = classify_git_blame_option(a) else {
                        return GitContentPolicy::Floor85;
                    };
                    if takes_next {
                        if i + 1 >= argv.len() || argv[i + 1] == "--" {
                            return GitContentPolicy::Floor85;
                        }
                        i += 2;
                    } else {
                        i += 1;
                    }
                    continue;
                }
                pre_dd_positionals.push(a);
                i += 1;
            }
            if saw_dd {
                // With `--`: zero pre-`--` positionals (any pre-`--` positional is a revision)
                // and exactly one post-`--` existing work-tree path.
                if !pre_dd_positionals.is_empty() || post_dd_positionals.len() != 1 {
                    return GitContentPolicy::Floor85;
                }
                let p = post_dd_positionals[0];
                let ok_path = if let Some(run_root) = ctx.run_root.as_deref() {
                    if run_root.exists() {
                        let base = ctx.cwd.as_deref().unwrap_or(run_root);
                        let cand = if Path::new(p).is_absolute() {
                            PathBuf::from(p)
                        } else {
                            base.join(p)
                        };
                        std::fs::symlink_metadata(&cand).is_ok()
                    } else {
                        !p.is_empty()
                    }
                } else {
                    !p.is_empty()
                };
                if ok_path {
                    return GitContentPolicy::AllowLow;
                }
                return GitContentPolicy::Floor85;
            }
            if pre_dd_positionals.len() == 1 {
                let p = pre_dd_positionals[0];
                let ok_path = is_unambiguous_existing_worktree_path(p, ctx)
                    || (ctx.run_root.as_deref().is_none_or(|r| !r.exists())
                        && !is_revision_like_or_ref(p, None, ctx)
                        && (p.contains('/') || p.contains('.')));
                if ok_path {
                    return GitContentPolicy::AllowLow;
                }
            }
            GitContentPolicy::Floor85
        }

        _ => GitContentPolicy::AllowLow,
    }
}

/// Returns true iff `remote` is a plain configured git remote name (`[A-Za-z0-9_-]+`, with no
/// `/`, `:`, `.`, or `@` that could turn it into a URL or filesystem path).
fn is_plain_git_remote_name(remote: &str) -> bool {
    !remote.is_empty()
        && remote
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// If `remote` names a local filesystem repository path (including `file://...`), returns that
/// local path for `classify_edit` inspection; returns `None` for network URLs or SCP remotes.
fn git_remote_as_local_path(remote: &str) -> Option<&str> {
    if let Some(p) = remote.strip_prefix("file://") {
        let p = p.strip_prefix("localhost").unwrap_or(p);
        return Some(p);
    }
    if remote.contains("://") || remote.contains(':') {
        return None;
    }
    if remote.contains('/')
        || remote.starts_with('.')
        || remote.starts_with('~')
        || remote.ends_with(".git")
    {
        return Some(remote);
    }
    None
}

/// M11: Extracts `<repository>` positional operand(s) for `git fetch`, `git pull`, and
/// `git ls-remote` (skipping space-separated option values, and handling `git fetch --multiple`).
fn extract_git_remote_operands<'a>(sub: &str, argv: &'a [String]) -> Vec<&'a str> {
    let mut remotes = Vec::new();
    let is_multiple = sub == "fetch"
        && argv
            .iter()
            .skip(2)
            .take_while(|a| a.as_str() != "--")
            .any(|a| a == "--multiple");
    let mut after_dd = false;
    let mut skip_next = false;
    for arg in argv.iter().skip(2) {
        if skip_next {
            skip_next = false;
            continue;
        }
        let a = arg.as_str();
        if !after_dd && a == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd && a.starts_with('-') {
            let takes_value = match sub {
                "fetch" => matches!(
                    a,
                    "-j" | "-u"
                        | "--depth"
                        | "--deepen"
                        | "--shallow-since"
                        | "--shallow-exclude"
                        | "--negotiation-tip"
                        | "--refmap"
                        | "--jobs"
                        | "--filter"
                        | "--submodule-prefix"
                        | "--server-option"
                        | "--upload-pack"
                ),
                "pull" => matches!(
                    a,
                    "-s" | "-X"
                        | "-j"
                        | "--strategy"
                        | "--strategy-option"
                        | "--depth"
                        | "--deepen"
                        | "--jobs"
                        | "--server-option"
                        | "--upload-pack"
                ),
                "ls-remote" => matches!(a, "-u" | "--sort" | "--server-option" | "--upload-pack"),
                _ => false,
            };
            if takes_value {
                skip_next = true;
            }
            continue;
        }
        remotes.push(a);
        if !is_multiple {
            break;
        }
    }
    remotes
}

/// Strips a `<rev>:` or `:[0-3]:` prefix from `git show` / `git cat-file` object specs.
fn strip_git_rev_path_prefix(arg: &str) -> Option<&str> {
    let rest = if let Some(after_colon) = arg.strip_prefix(':') {
        // Index stage spec `:0:.env`, `:1:.env`, `:2:.env`, `:3:.env` or bare `:.env`.
        after_colon
            .strip_prefix("0:")
            .or_else(|| after_colon.strip_prefix("1:"))
            .or_else(|| after_colon.strip_prefix("2:"))
            .or_else(|| after_colon.strip_prefix("3:"))
            .unwrap_or(after_colon)
    } else {
        let (_, path_part) = arg.split_once(':')?;
        path_part
    };
    if rest.is_empty() {
        None
    } else {
        Some(rest)
    }
}

struct ParsedGitPush<'a> {
    remote: Option<&'a str>,
    repo_opt: Option<&'a str>,
    refspecs: Vec<&'a str>,
    has_force: bool,
    is_delete: bool,
    has_disallowed_flag: bool,
}

fn parse_git_push_args(argv: &[String]) -> ParsedGitPush<'_> {
    let mut remote: Option<&str> = None;
    let mut repo_opt: Option<&str> = None;
    let mut refspecs: Vec<&str> = Vec::new();
    let mut has_force = false;
    let mut is_delete = false;
    let mut has_disallowed_flag = false;
    let mut after_dd = false;
    let mut i = 2usize;

    while i < argv.len() {
        let a = argv[i].as_str();
        if !after_dd && a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && a.starts_with('-') {
            if a == "-f"
                || a == "--force"
                || (!a.starts_with("--") && short_flag_contains(a, 'f'))
                || a.starts_with("--force-with-lease")
                || a == "--force-if-includes"
            {
                has_force = true;
            }
            if a == "--delete" || a == "-d" || (!a.starts_with("--") && short_flag_contains(a, 'd'))
            {
                is_delete = true;
            }
            if matches!(a, "--mirror" | "--all" | "--tags" | "--follow-tags") {
                has_disallowed_flag = true;
            }
            if a == "--repo" {
                has_disallowed_flag = true;
                if let Some(v) = argv.get(i + 1) {
                    repo_opt = Some(v.as_str());
                }
                i += 2;
                continue;
            }
            if let Some(v) = a.strip_prefix("--repo=") {
                has_disallowed_flag = true;
                repo_opt = Some(v);
                i += 1;
                continue;
            }
            if matches!(a, "--receive-pack" | "--exec" | "-o" | "--push-option") {
                has_disallowed_flag = true;
                i += 2;
                continue;
            }
            if a.starts_with("--receive-pack=")
                || a.starts_with("--exec=")
                || a.starts_with("--push-option=")
                || (a.starts_with("-o") && a.len() > 2)
            {
                has_disallowed_flag = true;
                i += 1;
                continue;
            }
            // L2: `--recurse-submodules` is allowed ONLY with `no` or `check`; `on-demand`,
            // `only`, bare `--recurse-submodules`, or any other value -> 85.
            if a == "--recurse-submodules" {
                match argv.get(i + 1).map(String::as_str) {
                    Some("no" | "check") => {
                        i += 2;
                    }
                    Some("on-demand" | "only") => {
                        has_disallowed_flag = true;
                        i += 2;
                    }
                    _ => {
                        has_disallowed_flag = true;
                        i += 1;
                    }
                }
                continue;
            }
            if let Some(v) = a.strip_prefix("--recurse-submodules=") {
                if !matches!(v, "no" | "check") {
                    has_disallowed_flag = true;
                }
                i += 1;
                continue;
            }
            i += 1;
            continue;
        }
        if remote.is_none() {
            remote = Some(a);
        } else {
            if a.starts_with('+') {
                has_force = true;
            }
            if a.starts_with(':') {
                is_delete = true;
            }
            // LOW: wildcard (`*`) or path-traversal (`..`) refspecs (`tamma/x/../../main`) -> 85.
            if a.contains('*') || a.contains("..") {
                has_disallowed_flag = true;
            }
            refspecs.push(a);
        }
        i += 1;
    }

    ParsedGitPush {
        remote,
        repo_opt,
        refspecs,
        has_force,
        is_delete,
        has_disallowed_flag,
    }
}

/// Infers deterministic syntactic facts from argv without spawning any external process
/// (classification must never execute programs inside an agent-controlled repository) and
/// without overriding caller-supplied facts.
fn infer_bash_facts(cmd0: &str, argv: &[String], ctx: &MatchContext, facts: &mut FactSet) {
    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());

    // 1. `rm` / `rmdir` / `unlink`: infer worst `path.scope`. Leave `path.tracked` unknown unless supplied
    //    by a trusted caller (worst-case `when_unknown = "false"` -> `fs.delete.untracked`, 50).
    if matches!(cmd0, "rm" | "rmdir" | "unlink") {
        let mut worst: Option<&str> = None;
        let mut after_dd = false;
        for arg in argv.iter().skip(1) {
            if !after_dd && arg == "--" {
                after_dd = true;
                continue;
            }
            if !after_dd && arg.starts_with('-') {
                continue;
            }
            for resolved in resolve_logical_paths_ctx(arg, cwd, ctx) {
                if let Some(sc) = infer_path_scope(&resolved, ctx) {
                    worst = Some(worse_path_scope(worst, sc));
                }
            }
        }
        if !facts.contains_key("path.scope") {
            if let Some(sc) = worst {
                facts.set("path.scope", sc);
            }
        }
    }

    // 2. `git` subcommands: infer syntactic flags (`push.force`, `branch.is_default`,
    //    `branch.owned_by_run`, `git.config.scope`, `worktree.dirty`, `path.scope`, `path.tracked`).
    //    Never spawn `git` during classification: unknown repo facts (`branch.pushed`,
    //    `commit.pushed`, `worktree.dirty`) fall back to the matrix's worst-case `when_unknown`.
    if cmd0 == "git" {
        match argv.get(1).map(String::as_str) {
            Some("push") => {
                let push = parse_git_push_args(argv);
                if !facts.contains_key("push.force") {
                    facts.set("push.force", if push.has_force { "true" } else { "false" });
                }
                let targets_default = push
                    .refspecs
                    .iter()
                    .any(|a| refspec_targets_default_branch(a));
                if targets_default && !facts.contains_key("branch.is_default") {
                    facts.set("branch.is_default", "true");
                }
                // H9 + H11: Infer `branch.owned_by_run = true` ONLY when:
                // - remote is a plain configured remote name (`[A-Za-z0-9_-]+`, present in
                //   `.git/config` when run_root exists on disk, and no local `<name>`/`<name>.git`
                //   exists in cwd);
                // - there is no `--repo`, `--receive-pack`/`--exec`, `--mirror`, `--all`, `--tags`,
                //   `--follow-tags`, `-o`/`--push-option`, `--delete`/`-d`/`:ref`, or `*` wildcard;
                // - at least one refspec is given and EVERY refspec's destination is `tamma/...`
                //   or `refs/heads/tamma/...`.
                if !push.is_delete
                    && !targets_default
                    && !push.has_disallowed_flag
                    && !facts.contains_key("branch.owned_by_run")
                    && push
                        .remote
                        .is_some_and(|r| is_verified_configured_git_remote(r, ctx))
                    && !push.refspecs.is_empty()
                    && push
                        .refspecs
                        .iter()
                        .all(|a| refspec_targets_tamma_run_branch(a))
                {
                    facts.set("branch.owned_by_run", "true");
                    if !facts.contains_key("branch.is_default") {
                        facts.set("branch.is_default", "false");
                    }
                }
            }
            Some("rm") => {
                // `git rm` only removes git-tracked files.
                if !facts.contains_key("path.tracked") {
                    facts.set("path.tracked", "true");
                }
                if !facts.contains_key("path.scope") {
                    let mut worst: Option<&str> = None;
                    let mut after_dd = false;
                    for arg in argv.iter().skip(2) {
                        if !after_dd && arg == "--" {
                            after_dd = true;
                            continue;
                        }
                        if !after_dd && arg.starts_with('-') {
                            continue;
                        }
                        if arg.starts_with(':') {
                            worst = Some("outside");
                            continue;
                        }
                        for resolved in resolve_logical_paths_ctx(arg, cwd, ctx) {
                            if let Some(sc) = infer_path_scope(&resolved, ctx) {
                                worst = Some(worse_path_scope(worst, sc));
                            }
                        }
                    }
                    if let Some(sc) = worst {
                        facts.set("path.scope", sc);
                    }
                }
            }
            Some("clean") => {
                if !facts.contains_key("path.scope") {
                    let mut worst: Option<&str> = None;
                    let mut after_dd = false;
                    for arg in argv.iter().skip(2) {
                        if !after_dd && arg == "--" {
                            after_dd = true;
                            continue;
                        }
                        if !after_dd && arg.starts_with('-') {
                            continue;
                        }
                        for resolved in resolve_logical_paths_ctx(arg, cwd, ctx) {
                            if let Some(sc) = infer_path_scope(&resolved, ctx) {
                                worst = Some(worse_path_scope(worst, sc));
                            }
                        }
                    }
                    if let Some(sc) = worst {
                        facts.set("path.scope", sc);
                    } else if let Some(c) = cwd {
                        let cwd_res = ResolvedPath {
                            path: normalize_path(c),
                            raw_joined: c.to_path_buf(),
                            unplaceable: false,
                            expanded_raw: c.to_string_lossy().into_owned(),
                        };
                        if let Some(sc) = infer_path_scope(&cwd_res, ctx) {
                            facts.set("path.scope", sc);
                        }
                    }
                }
            }
            Some("config") => {
                if !facts.contains_key("git.config.scope") {
                    let is_global = argv
                        .iter()
                        .skip(2)
                        .any(|a| is_git_config_global_or_system_flag(a.as_str()));
                    let has_file_flag = argv
                        .iter()
                        .skip(2)
                        .any(|a| matches!(a.as_str(), "-f" | "--file") || a.starts_with("--file="));
                    let is_local = argv.iter().skip(2).any(|a| a == "--local");
                    if is_global {
                        facts.set("git.config.scope", "global");
                    } else if !has_file_flag
                        && (is_local || !argv.iter().skip(2).any(|a| a.starts_with("--")))
                    {
                        // `git config user.email x@y.z` without `--global`/`--system`/`--file` is local.
                        facts.set("git.config.scope", "local");
                    }
                }
            }
            Some("branch") => {
                if !facts.contains_key("branch.merged") {
                    let has_force = argv.iter().skip(2).any(|a| {
                        a == "-D"
                            || a == "-f"
                            || a == "--force"
                            || (!a.starts_with("--")
                                && (short_flag_contains(a, 'D') || short_flag_contains(a, 'f')))
                    });
                    let has_delete = argv.iter().skip(2).any(|a| {
                        a == "-d"
                            || a == "--delete"
                            || (!a.starts_with("--") && short_flag_contains(a, 'd'))
                    });
                    if has_force {
                        facts.set("branch.merged", "false");
                    } else if has_delete {
                        // `git branch -d` without `-f`/`--force`/`-D` itself refuses unmerged branches.
                        facts.set("branch.merged", "true");
                    }
                }
            }
            Some("worktree")
                if argv.get(2).map(String::as_str) == Some("remove")
                    && !facts.contains_key("worktree.dirty")
                    && argv
                        .iter()
                        .skip(3)
                        .any(|a| matches!(a.as_str(), "-f" | "--force")) =>
            {
                facts.set("worktree.dirty", "true");
            }
            _ => {}
        }
    }

    // 3. `curl` / `wget`: infer `request.body` (`--json`, `--form-string`, `-d`, `-F`, `-T`, `-X POST`, etc.).
    if cmd0 == "curl" && !facts.contains_key("request.body") {
        let has_send_flag = argv.iter().skip(1).any(|a| {
            matches!(
                a.as_str(),
                "-d" | "--data"
                    | "--data-raw"
                    | "--data-binary"
                    | "--data-urlencode"
                    | "--data-ascii"
                    | "--json"
                    | "-F"
                    | "--form"
                    | "--form-string"
                    | "-T"
                    | "--upload-file"
            ) || a.starts_with("--data")
                || a.starts_with("--json=")
                || a.starts_with("--form=")
                || a.starts_with("--form-string=")
                || a.starts_with("--upload-file=")
                || (a.starts_with("-d") && a.len() > 2)
                || (a.starts_with("-F") && a.len() > 2)
                || (a.starts_with("-T") && a.len() > 2)
                || (a.starts_with("-X")
                    && a.len() > 2
                    && !matches!(a[2..].to_ascii_uppercase().as_str(), "GET" | "HEAD"))
        }) || argv.windows(2).any(|w| {
            matches!(w[0].as_str(), "-X" | "--request")
                && !matches!(w[1].to_ascii_uppercase().as_str(), "GET" | "HEAD")
        });
        facts.set(
            "request.body",
            if has_send_flag { "present" } else { "none" },
        );
    }
    if cmd0 == "wget" && !facts.contains_key("request.body") {
        let has_post = argv
            .iter()
            .skip(1)
            .any(|a| a.starts_with("--post") || a.starts_with("--body"));
        facts.set("request.body", if has_post { "present" } else { "none" });
    }

    // 4. `docker run` / `podman run` / `docker compose up`: infer `container.privileged` & `mounts.outside_project`.
    if matches!(cmd0, "docker" | "podman") && argv.get(1).map(String::as_str) == Some("run") {
        let privileged = argv.iter().any(|a| {
            a == "--privileged"
                || a == "--cap-add"
                || a.starts_with("--cap-add=")
                || a == "--device"
                || a.starts_with("--device=")
                || a == "--security-opt"
                || a.starts_with("--security-opt=")
                || a == "--volumes-from"
                || a.starts_with("--volumes-from=")
                || matches!(
                    a.as_str(),
                    "--pid=host"
                        | "--userns=host"
                        | "--network=host"
                        | "--net=host"
                        | "--ipc=host"
                        | "--uts=host"
                )
        }) || argv.windows(2).any(|w| {
            matches!(
                w[0].as_str(),
                "--pid" | "--userns" | "--network" | "--net" | "--ipc" | "--uts"
            ) && w[1] == "host"
        });
        if !facts.contains_key("container.privileged") {
            facts.set(
                "container.privileged",
                if privileged { "true" } else { "false" },
            );
        }
        if !facts.contains_key("mounts.outside_project") {
            // `--privileged` and host-namespace/device/capability flags grant host access.
            let mut outside = privileged;
            for i in 2..argv.len() {
                let arg = argv[i].as_str();
                if arg == "--mount" {
                    if let Some(spec) = argv.get(i + 1) {
                        if spec.contains("volume-opt=") {
                            outside = true;
                        }
                    }
                } else if let Some(rest) = arg.strip_prefix("--mount=") {
                    if rest.contains("volume-opt=") {
                        outside = true;
                    }
                }
                let host_mount = if matches!(arg, "-v" | "--volume") {
                    argv.get(i + 1)
                        .and_then(|spec| spec.split(':').next())
                        .map(str::to_owned)
                } else if let Some(rest) = arg.strip_prefix("--volume=") {
                    rest.split(':').next().map(str::to_owned)
                } else if let Some(rest) = arg.strip_prefix("-v") {
                    // Attached `-v/:/host` form.
                    if !rest.is_empty() {
                        rest.split(':').next().map(str::to_owned)
                    } else {
                        None
                    }
                } else if arg == "--mount" {
                    argv.get(i + 1)
                        .and_then(|spec| parse_docker_mount_source(spec))
                } else if let Some(rest) = arg.strip_prefix("--mount=") {
                    parse_docker_mount_source(rest)
                } else {
                    None
                };
                if let Some(host_path) = host_mount {
                    for resolved in resolve_logical_paths_ctx(&host_path, cwd, ctx) {
                        if resolved.unplaceable || infer_path_scope(&resolved, ctx) != Some("run") {
                            outside = true;
                        }
                    }
                }
            }
            facts.set(
                "mounts.outside_project",
                if outside { "true" } else { "false" },
            );
        }
    }
    if matches!(cmd0, "docker" | "podman")
        && argv.get(1).map(String::as_str) == Some("compose")
        && argv.get(2).map(String::as_str) == Some("up")
    {
        if !facts.contains_key("container.privileged") {
            facts.set("container.privileged", "false");
        }
        if !facts.contains_key("mounts.outside_project") {
            facts.set("mounts.outside_project", "false");
        }
    }

    // 5. `kubectl ... -n <ns>` & `vercel env add`: infer `env` from flags when explicit.
    if cmd0 == "kubectl" && !facts.contains_key("env") {
        for i in 1..argv.len() {
            let ns = if matches!(argv[i].as_str(), "-n" | "--namespace") {
                argv.get(i + 1).map(String::as_str)
            } else {
                argv[i].strip_prefix("--namespace=")
            };
            if let Some(ns) = ns {
                let lower = ns.to_ascii_lowercase();
                if matches!(lower.as_str(), "dev" | "qa" | "uat" | "staging") {
                    facts.set("env", &lower);
                } else if matches!(lower.as_str(), "prod" | "production") {
                    facts.set("env", "production");
                }
            }
        }
    }

    // 6. `gh pr review` / `gh repo create` / `gh issue close`:
    if cmd0 == "gh" {
        if argv.get(1).map(String::as_str) == Some("pr")
            && argv.get(2).map(String::as_str) == Some("review")
            && !facts.contains_key("review.event")
        {
            if argv.iter().any(|a| a == "--approve" || a == "-a") {
                facts.set("review.event", "approve");
            } else if argv.iter().any(|a| a == "--request-changes" || a == "-r") {
                facts.set("review.event", "request_changes");
            } else if argv.iter().any(|a| a == "--comment" || a == "-c") {
                facts.set("review.event", "comment");
            }
        }
        if argv.get(1).map(String::as_str) == Some("repo")
            && argv.get(2).map(String::as_str) == Some("create")
            && !facts.contains_key("repo.visibility")
        {
            if argv.iter().any(|a| a == "--private") {
                facts.set("repo.visibility", "private");
            } else if argv.iter().any(|a| a == "--public") {
                facts.set("repo.visibility", "public");
            }
        }
        if argv.get(1).map(String::as_str) == Some("issue")
            && argv.get(2).map(String::as_str) == Some("close")
            && !facts.contains_key("status.terminal")
        {
            facts.set("status.terminal", "true");
        }
    }
}

/// Parses `source=...` or `src=...` from a docker `--mount type=bind,source=/,target=/host` spec.
fn parse_docker_mount_source(spec: &str) -> Option<String> {
    let mut is_bind = false;
    let mut source = None;
    for part in spec.split(',') {
        if let Some((k, v)) = part.split_once('=') {
            match k.trim() {
                "type" if v.trim() == "bind" => is_bind = true,
                "source" | "src" => source = Some(v.trim().to_owned()),
                _ => {}
            }
        }
    }
    if source.is_some() {
        source
    } else if is_bind {
        // Bind mount without parseable source -> treat as outside.
        Some("/".to_owned())
    } else {
        None
    }
}

fn xxd_is_revert(argv: &[String]) -> bool {
    argv.iter().skip(1).any(|a| {
        a == "-r" || a == "-revert" || (!a.starts_with("--") && short_flag_contains(a, 'r'))
    })
}

/// Returns true if `cmd0`/`argv` is a file-reading command whose outside-project operands should
/// elevate to `fs.read.outside` (90) as well as `fs.read.secrets` (101).
fn is_file_read_command(cmd0: &str, argv: &[String]) -> bool {
    if cmd0 == "xxd" {
        return !xxd_is_revert(argv);
    }
    if matches!(
        cmd0,
        "cat"
            | "head"
            | "tail"
            | "ls"
            | "rg"
            | "grep"
            | "find"
            | "wc"
            | "bat"
            | "less"
            | "more"
            | "nl"
            | "hexdump"
            | "od"
            | "strings"
            | "file"
            | "stat"
            | "jq"
            | "awk"
            | "cut"
            | "sort"
            | "uniq"
            | "diff"
            | "cmp"
    ) {
        return true;
    }
    if cmd0 == "sed" && !sed_is_in_place(argv) {
        return true;
    }
    if cmd0 == "git"
        && argv.get(1).map(String::as_str) == Some("diff")
        && argv.iter().any(|a| a == "--no-index")
    {
        return true;
    }
    false
}

/// Extracts candidate file-read paths from ANY command's operands (plain operands, `@file`,
/// `k=@file` unless `--form-string`, `if=file`, `--upload-file`, `-d@file`, etc.) for universal
/// `fs.read.secrets` (101) inspection.
fn extract_universal_read_operands(cmd0: &str, argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let skip_start = if cmd0 == "git" { 2 } else { 1 };
    let mut prev_flag: Option<&str> = None;

    for arg in argv.iter().skip(skip_start) {
        let a = arg.as_str();
        // Skip URLs (`https://...`, `http://...`, `ssh://...`, `git://...`).
        if a.contains("://") {
            prev_flag = None;
            continue;
        }
        // `curl --form-string k=@.env` sends literal text and does NOT read `@` files.
        let is_form_string = prev_flag == Some("--form-string") || a.starts_with("--form-string=");

        if a.starts_with('-') {
            // Inspect attached file references on flags (`-d@file`, `--data=@file`, `--json=@file`,
            // `--upload-file=file`, `--file=file`, `-Fkey=@file`).
            if !is_form_string {
                if let Some(rest) = a
                    .strip_prefix("--data=@")
                    .or_else(|| a.strip_prefix("--data-raw=@"))
                    .or_else(|| a.strip_prefix("--data-binary=@"))
                    .or_else(|| a.strip_prefix("--data-urlencode=@"))
                    .or_else(|| a.strip_prefix("--json=@"))
                    .or_else(|| a.strip_prefix("-d@"))
                    .or_else(|| a.strip_prefix("--upload-file="))
                    .or_else(|| a.strip_prefix("--file="))
                {
                    if !rest.is_empty() && rest != "-" {
                        out.push(rest.to_owned());
                    }
                } else if let Some((_, rhs)) = a.split_once("=@") {
                    if !rhs.is_empty() && rhs != "-" {
                        out.push(rhs.to_owned());
                    }
                } else if a.starts_with("--") {
                    if let Some((flag, rhs)) = a.split_once('=') {
                        let is_filter_flag = matches!(flag, "--exclude" | "--exclude-dir")
                            || (matches!(cmd0, "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack")
                                && matches!(flag, "--include" | "--glob" | "--iglob"));
                        if !is_filter_flag && !rhs.is_empty() && rhs != "-" && !rhs.contains("://")
                        {
                            out.push(rhs.to_owned());
                        }
                    }
                }
            }
            prev_flag = Some(a);
            continue;
        }

        // Non-flag operand: skip pattern arguments to exclusion/filter flags (`--exclude .env*`).
        let prev_is_filter = matches!(prev_flag, Some("--exclude" | "--exclude-dir"))
            || (matches!(cmd0, "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack")
                && matches!(prev_flag, Some("--include" | "--glob" | "--iglob" | "-g")));
        if prev_is_filter {
            prev_flag = None;
            continue;
        }
        if let Some(rest) = a.strip_prefix("if=") {
            if !rest.is_empty() {
                out.push(rest.to_owned());
            }
        } else if !is_form_string {
            if let Some(rest) = a.strip_prefix('@') {
                if !rest.is_empty() && rest != "-" {
                    out.push(rest.to_owned());
                }
            } else if let Some((_, rhs)) = a.split_once("=@") {
                if !rhs.is_empty() && rhs != "-" {
                    out.push(rhs.to_owned());
                }
            } else {
                // Plain operand (skip `host:path` remote spec for scp; check local path operands).
                if !(cmd0 == "scp" && a.contains(':') && !a.starts_with('/') && !a.starts_with('~'))
                {
                    out.push(a.to_owned());
                }
            }
        }
        prev_flag = None;
    }
    out
}

/// Per-command flag-arity table for file-reading commands: flags that NEVER consume a following
/// argument (`cat -n`, `cat -A`, `ls -A`, `tail -f`, `wc -c`, `grep -n`, etc.) NEVER swallow
/// the file operand!
fn read_flag_takes_value(cmd0: &str, flag: &str) -> bool {
    match cmd0 {
        "cat" | "wc" | "less" | "more" | "nl" | "xxd" | "hexdump" | "od" | "strings" | "file"
        | "stat" | "cmp" => false,
        "ls" => matches!(flag, "-w" | "-I" | "--width" | "--ignore" | "--hide"),
        "head" | "tail" => matches!(flag, "-n" | "-c" | "--lines" | "--bytes"),
        "grep" | "egrep" | "fgrep" | "rg" => matches!(
            flag,
            "-e" | "-f"
                | "-m"
                | "-A"
                | "-B"
                | "-C"
                | "-g"
                | "-t"
                | "-T"
                | "-d"
                | "-D"
                | "-E"
                | "-M"
                | "-j"
                | "--regexp"
                | "--file"
                | "--max-count"
                | "--after-context"
                | "--before-context"
                | "--context"
                | "--glob"
                | "--iglob"
                | "--ignore-file"
                | "--type"
                | "--type-not"
                | "--type-add"
                | "--type-clear"
                | "--pre"
                | "--pre-glob"
                | "--directories"
                | "--devices"
                | "--include"
                | "--exclude"
                | "--exclude-dir"
                | "--exclude-from"
                | "--label"
                | "--binary-files"
                | "--color"
                | "--colour"
                | "--colors"
                | "--max-depth"
                | "--max-filesize"
                | "--encoding"
                | "--max-columns"
                | "--engine"
                | "--threads"
                | "--sort"
                | "--sortr"
                | "--replace"
        ),
        "find" => matches!(
            flag,
            "-maxdepth"
                | "-mindepth"
                | "-name"
                | "-iname"
                | "-path"
                | "-ipath"
                | "-regex"
                | "-type"
                | "-mtime"
                | "-size"
                | "-perm"
                | "-user"
                | "-group"
                | "-newer"
                | "-printf"
        ),
        "awk" | "gawk" | "mawk" | "nawk" => {
            matches!(
                flag,
                "-F" | "-v" | "-f" | "-i" | "--include" | "-l" | "--load"
            )
        }
        "sed" => matches!(flag, "-e" | "-f"),
        "jq" => matches!(
            flag,
            "-f" | "--from-file" | "--arg" | "--argjson" | "--slurpfile"
        ),
        "bat" => matches!(
            flag,
            "-l" | "-r" | "--language" | "--theme" | "--line-range"
        ),
        "cut" => matches!(flag, "-d" | "-f" | "-c" | "-b"),
        "sort" => matches!(flag, "-k" | "-t" | "-o" | "-T"),
        "diff" => matches!(flag, "-U" | "-C" | "-I" | "-x" | "-X"),
        _ => false,
    }
}

fn extract_read_command_paths(cmd0: &str, argv: &[String]) -> Vec<String> {
    if cmd0 == "find" {
        return extract_find_start_paths(argv);
    }
    let start_idx = if cmd0 == "git" { 2 } else { 1 };
    let mut paths = Vec::new();
    let mut after_dd = false;
    let mut skip_next = false;
    let mut next_is_read_file = false;
    let mut needs_script_or_pattern = matches!(
        cmd0,
        "grep" | "egrep" | "fgrep" | "rg" | "awk" | "jq" | "sed"
    ) && !(cmd0 == "rg"
        && argv.iter().skip(1).any(|a| a == "--files"));

    for arg in argv.iter().skip(start_idx) {
        if next_is_read_file {
            next_is_read_file = false;
            paths.push(arg.clone());
            continue;
        }
        if skip_next {
            skip_next = false;
            continue;
        }
        if !after_dd && arg == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd && arg.starts_with('-') {
            if matches!(
                cmd0,
                "grep" | "egrep" | "fgrep" | "rg" | "awk" | "sed" | "jq"
            ) {
                if matches!(arg.as_str(), "-f" | "--file" | "--from-file") {
                    needs_script_or_pattern = false;
                    next_is_read_file = true;
                    continue;
                }
                if let Some(fp) = arg
                    .strip_prefix("--file=")
                    .or_else(|| arg.strip_prefix("--from-file="))
                {
                    needs_script_or_pattern = false;
                    if !fp.is_empty() && fp != "-" && fp != "/dev/null" {
                        paths.push(fp.to_owned());
                    }
                    continue;
                }
                if matches!(arg.as_str(), "-e" | "--regexp") {
                    needs_script_or_pattern = false;
                    skip_next = true;
                    continue;
                }
                if arg.starts_with("--regexp=") {
                    needs_script_or_pattern = false;
                    continue;
                }
                // Clustered short flags ending in `e` (`grep -re KEY path`) or with attached
                // pattern (`grep -reKEY path`) supply the pattern without consuming a positional.
                if matches!(cmd0, "grep" | "egrep" | "fgrep")
                    && arg.starts_with('-')
                    && !arg.starts_with("--")
                    && arg.len() > 2
                {
                    if let Some(pos_e) = arg[1..].find('e') {
                        needs_script_or_pattern = false;
                        if 1 + pos_e + 1 == arg.len() {
                            skip_next = true;
                        }
                        continue;
                    }
                }
            }
            if read_flag_takes_value(cmd0, arg) {
                skip_next = true;
            }
            continue;
        }
        if needs_script_or_pattern {
            needs_script_or_pattern = false;
            continue;
        }
        if arg != "/dev/null" && arg != "-" {
            paths.push(arg.clone());
        }
    }
    paths
}

fn extract_find_start_paths(argv: &[String]) -> Vec<String> {
    let mut paths = Vec::new();
    for arg in argv.iter().skip(1) {
        if arg.starts_with('-') || matches!(arg.as_str(), "(" | "!" | ",") {
            break;
        }
        paths.push(arg.clone());
    }
    if paths.is_empty() {
        paths.push(".".to_owned());
    }
    paths
}

fn find_has_filter_predicate(argv: &[String]) -> bool {
    argv.iter().skip(1).any(|a| {
        matches!(
            a.as_str(),
            "-name"
                | "-iname"
                | "-path"
                | "-ipath"
                | "-regex"
                | "-iregex"
                | "-type"
                | "-empty"
                | "-mtime"
                | "-mmin"
                | "-size"
                | "-newer"
                | "-maxdepth"
                | "-mindepth"
        )
    })
}

/// Returns true if `sed` is invoked with in-place editing (`-i`, `-i.bak`, `-ni`, `-Ein`, `-sni`,
/// `--in-place`, `--in-place=...`) BEFORE `--` (so `sed -n 1p -- -i src/x.rs` is NOT in-place).
fn sed_is_in_place(argv: &[String]) -> bool {
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            break;
        }
        if matches!(a, "-e" | "-f" | "--expression" | "--file") {
            i += 2;
            continue;
        }
        if a == "--in-place"
            || a.starts_with("--in-place=")
            || (a.starts_with("--in-p")
                && "--in-place".starts_with(a.split('=').next().unwrap_or(a)))
        {
            return true;
        }
        if a.starts_with('-') && !a.starts_with("--") && a.len() > 1 {
            // Stop scanning a short cluster at `e` or `f` since the rest is the expression/file value.
            for ch in a[1..].chars() {
                if ch == 'i' {
                    return true;
                }
                if ch == 'e' || ch == 'f' {
                    break;
                }
            }
        }
        i += 1;
    }
    false
}

/// Structural rule C2 (H8): returns `true` if `sed` `-i` / `--in-place` specifies a backup
/// suffix containing `/` or `*` (GNU sed expands `*` to the filename and writes the backup to
/// that path, potentially outside the project -> `fs.write.outside` 101).
fn sed_has_dangerous_backup_suffix(argv: &[String]) -> bool {
    let has_script_flag = argv.iter().skip(1).any(|a| {
        matches!(a.as_str(), "-e" | "-f" | "--expression" | "--file")
            || a.starts_with("-e")
            || a.starts_with("-f")
            || a.starts_with("--expression=")
            || a.starts_with("--file=")
    });
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            break;
        }
        if matches!(a, "-e" | "-f" | "--expression" | "--file") {
            i += 2;
            continue;
        }
        if let Some((opt, suf)) = a.split_once('=') {
            if (opt == "--in-place" || (opt.starts_with("--in-p") && "--in-place".starts_with(opt)))
                && (suf.contains('/') || suf.contains('*'))
            {
                return true;
            }
            i += 1;
            continue;
        }
        if a.starts_with('-') && !a.starts_with("--") && a.len() > 1 {
            let mut chars = a[1..].chars();
            while let Some(ch) = chars.next() {
                if ch == 'e' || ch == 'f' {
                    break;
                }
                if ch == 'i' {
                    let attached: String = chars.collect();
                    if attached.contains('/') || attached.contains('*') {
                        return true;
                    }
                    // BSD spaced `-i SUFFIX`: only unambiguously a suffix when `-e`/`-f` is present.
                    if attached.is_empty() && has_script_flag {
                        if let Some(next) = argv.get(i + 1) {
                            if next.contains('/') || next.contains('*') {
                                return true;
                            }
                        }
                    }
                    break;
                }
            }
        }
        i += 1;
    }
    false
}

/// Structural rule C3 (M1): detects GNU `awk -i inplace` / `-iinplace` / `--include inplace` /
/// `--include=inplace` (including `inplace.awk`), which edits file operands in place.
fn awk_is_in_place(argv: &[String]) -> bool {
    let is_inplace_mod = |val: &str| -> bool {
        let base = val.rsplit(['/', '\\']).next().unwrap_or(val);
        base == "inplace" || base == "inplace.awk"
    };
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            break;
        }
        if matches!(a, "-i" | "--include" | "-l" | "--load") {
            if argv.get(i + 1).is_some_and(|v| is_inplace_mod(v)) {
                return true;
            }
            i += 2;
            continue;
        }
        if let Some(v) = a
            .strip_prefix("--include=")
            .or_else(|| a.strip_prefix("--load="))
            .or_else(|| a.strip_prefix("-i").filter(|r| !r.is_empty()))
            .or_else(|| a.strip_prefix("-l").filter(|r| !r.is_empty()))
        {
            if is_inplace_mod(v) {
                return true;
            }
        }
        if matches!(a, "-F" | "-v" | "-f" | "--file" | "-e" | "--source") {
            i += 2;
            continue;
        }
        i += 1;
    }
    false
}

/// Structural rule B3: extracts read/write paths from value-taking options (`cargo --manifest-path`,
/// `curl`/`wget` `file://` URLs, `npm`/`pnpm`/`yarn` `--prefix`, `pip` `-r`/`--target`/`--prefix`/
/// `--root`, `bundle` `--gemfile`/`--path`, `dotnet restore <path>`) and flags non-http/https/ftp
/// URL schemes for `curl`/`wget` so `net.download` / `web.fetch` cannot accept `file://`.
fn extract_b3_option_paths_and_schemes(
    cmd0: &str,
    argv: &[String],
) -> (Vec<String>, Vec<String>, bool) {
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    let mut floor_85 = false;

    let extract_opt_val =
        |argv: &[String], idx: usize, names: &[&str]| -> Option<(String, usize)> {
            let a = argv[idx].as_str();
            for &name in names {
                if a == name {
                    return argv.get(idx + 1).map(|v| (v.clone(), 2));
                }
                if let Some(rest) = a.strip_prefix(name) {
                    if let Some(val) = rest.strip_prefix('=') {
                        return Some((val.to_owned(), 1));
                    }
                    if name.len() == 2 && !name.starts_with("--") && !rest.is_empty() {
                        return Some((rest.to_owned(), 1));
                    }
                }
            }
            None
        };

    match cmd0 {
        "cargo" => {
            let mut i = 1usize;
            while i < argv.len() {
                if argv[i] == "--" {
                    break;
                }
                if let Some((val, step)) = extract_opt_val(argv, i, &["--manifest-path"]) {
                    writes.push(val);
                    i += step;
                    continue;
                }
                i += 1;
            }
        }
        "curl" | "wget" => {
            let mut i = 1usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                let candidate = if let Some(val) = a.strip_prefix("--url=") {
                    Some(val)
                } else if a == "--url" {
                    argv.get(i + 1).map(String::as_str)
                } else if !a.starts_with('-') {
                    Some(a)
                } else {
                    None
                };
                if let Some(url) = candidate {
                    if let Some((scheme, rest)) = url.split_once("://") {
                        let lower = scheme.to_ascii_lowercase();
                        if lower == "file" {
                            let path = rest.strip_prefix("localhost").unwrap_or(rest);
                            if !path.is_empty() {
                                reads.push(path.to_owned());
                            }
                            floor_85 = true;
                        } else if !matches!(lower.as_str(), "http" | "https" | "ftp") {
                            floor_85 = true;
                        }
                    }
                }
                i += 1;
            }
        }
        "npm" | "pnpm" | "yarn" => {
            let mut i = 1usize;
            while i < argv.len() {
                if argv[i] == "--" {
                    break;
                }
                if let Some((val, step)) = extract_opt_val(argv, i, &["--prefix"]) {
                    writes.push(val);
                    floor_85 = true;
                    i += step;
                    continue;
                }
                i += 1;
            }
        }
        "pip" | "pip3" => {
            let mut i = 1usize;
            while i < argv.len() {
                if argv[i] == "--" {
                    break;
                }
                if let Some((val, step)) =
                    extract_opt_val(argv, i, &["-r", "--requirement", "--constraint"])
                {
                    reads.push(val);
                    i += step;
                    continue;
                }
                if let Some((val, step)) =
                    extract_opt_val(argv, i, &["-t", "--target", "--prefix", "--root"])
                {
                    writes.push(val);
                    floor_85 = true;
                    i += step;
                    continue;
                }
                i += 1;
            }
        }
        "bundle" => {
            let mut i = 1usize;
            while i < argv.len() {
                if argv[i] == "--" {
                    break;
                }
                if let Some((val, step)) = extract_opt_val(argv, i, &["--gemfile"]) {
                    reads.push(val);
                    floor_85 = true;
                    i += step;
                    continue;
                }
                if let Some((val, step)) = extract_opt_val(argv, i, &["--path"]) {
                    writes.push(val);
                    floor_85 = true;
                    i += step;
                    continue;
                }
                i += 1;
            }
        }
        "dotnet" if argv.get(1).map(String::as_str) == Some("restore") => {
            let mut i = 2usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if a == "--" {
                    break;
                }
                if a.starts_with('-') {
                    if matches!(a, "-v" | "--verbosity" | "-r" | "--runtime") {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                reads.push(a.to_owned());
                i += 1;
            }
        }
        "xcodebuild" => {
            let mut i = 1usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if a == "--" {
                    break;
                }
                if matches!(
                    a,
                    "-derivedDataPath" | "-resultBundlePath" | "-archivePath" | "-exportPath"
                ) {
                    if let Some(val) = argv.get(i + 1) {
                        writes.push(val.clone());
                    }
                    i += 2;
                    continue;
                }
                if matches!(
                    a,
                    "-project" | "-workspace" | "-xcconfig" | "-exportOptionsPlist"
                ) {
                    if let Some(val) = argv.get(i + 1) {
                        reads.push(val.clone());
                    }
                    i += 2;
                    continue;
                }
                if !a.starts_with('-') {
                    if let Some((key, val)) = a.split_once('=') {
                        floor_85 = true;
                        let upper = key.to_ascii_uppercase();
                        if !val.is_empty()
                            && (upper.ends_with("ROOT")
                                || upper.ends_with("_DIR")
                                || upper.ends_with("_PATH")
                                || upper.contains("PATH")
                                || upper.contains("DIR")
                                || val.starts_with('/')
                                || val.starts_with('~')
                                || val.starts_with(".."))
                        {
                            writes.push(val.to_owned());
                        }
                    }
                }
                i += 1;
            }
        }
        "xcrun" if argv.get(1).map(String::as_str) == Some("simctl") => {
            let sub = argv.get(2).map(String::as_str).unwrap_or("");
            match sub {
                "io" => {
                    // `xcrun simctl io <device> screenshot|recordVideo [flags] <path>`
                    let mut pos = Vec::new();
                    for a in argv.iter().skip(3) {
                        if a.starts_with('-') {
                            continue;
                        }
                        pos.push(a.as_str());
                    }
                    if pos.len() >= 3 && matches!(pos[1], "screenshot" | "recordVideo") {
                        writes.push(pos[2].to_owned());
                    }
                }
                "install" => {
                    // `xcrun simctl install <device> <path>`
                    let pos: Vec<&str> = argv
                        .iter()
                        .skip(3)
                        .filter(|a| !a.starts_with('-'))
                        .map(String::as_str)
                        .collect();
                    if let Some(path) = pos.get(1) {
                        reads.push((*path).to_owned());
                    }
                }
                "addmedia" | "keychain" | "privacy" | "spawn" | "launch" => {
                    if sub != "launch" {
                        floor_85 = true;
                    }
                    let pos: Vec<&str> = argv
                        .iter()
                        .skip(3)
                        .filter(|a| !a.starts_with('-'))
                        .map(String::as_str)
                        .collect();
                    for arg in pos.into_iter().skip(1) {
                        if arg.contains('/') || arg.starts_with('~') || arg.starts_with('.') {
                            reads.push(arg.to_owned());
                        }
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }

    (reads, writes, floor_85)
}

/// Extracts the value of a short option `opt` from a single-dash flag or cluster:
/// - `-o/etc/hosts` or `-sSo/etc/hosts` -> `Some(("/etc/hosts", false))`
/// - `-o /etc/hosts` or `-so /etc/hosts` -> `Some(("/etc/hosts", true))`
fn extract_clustered_short_opt_value(
    arg: &str,
    opt: char,
    next: Option<&String>,
) -> Option<(String, bool)> {
    let body = arg.strip_prefix('-')?;
    if body.is_empty() || body.starts_with('-') {
        return None;
    }
    let idx = body.find(opt)?;
    // Every character before `opt` in the cluster must be an ASCII short flag letter/digit.
    if !body[..idx].bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let after = &body[idx + opt.len_utf8()..];
    if !after.is_empty() {
        Some((after.to_owned(), false))
    } else {
        next.map(|v| (v.clone(), true))
    }
}

/// Returns true if `ln` is invoked with `-s` / `--symbolic` (creating a symbolic link).
fn ln_is_symbolic(argv: &[String]) -> bool {
    for arg in argv.iter().skip(1) {
        if arg == "--" {
            break;
        }
        if arg == "--symbolic" || (!arg.starts_with("--") && short_flag_contains(arg, 's')) {
            return true;
        }
    }
    false
}

/// Returns the link path(s) created by a `ln` invocation (used for tracking intra-command links).
fn extract_ln_created_link_paths(argv: &[String]) -> Vec<String> {
    let mut after_dd = false;
    let mut target_dir: Option<String> = None;
    let mut positional = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if !after_dd && arg == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && arg.starts_with('-') {
            if matches!(arg, "-t" | "--target-directory") {
                if let Some(d) = argv.get(i + 1) {
                    target_dir = Some(d.clone());
                }
                i += 2;
                continue;
            }
            if let Some(d) = arg.strip_prefix("--target-directory=") {
                target_dir = Some(d.to_owned());
                i += 1;
                continue;
            }
            if let Some((d, consumed_next)) =
                extract_clustered_short_opt_value(arg, 't', argv.get(i + 1))
            {
                target_dir = Some(d);
                i += if consumed_next { 2 } else { 1 };
                continue;
            }
            if matches!(arg, "-S" | "--suffix") {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        positional.push(arg.to_owned());
        i += 1;
    }
    if let Some(dir) = target_dir {
        let mut out = Vec::new();
        for src in &positional {
            let base = src.rsplit('/').next().unwrap_or(src);
            if !base.is_empty() {
                out.push(format!("{}/{}", dir.trim_end_matches('/'), base));
            }
        }
        if out.is_empty() {
            out.push(dir);
        }
        out
    } else if positional.len() >= 2 {
        vec![positional.last().cloned().unwrap_or_default()]
    } else if let Some(only) = positional.first() {
        let base = only.rsplit('/').next().unwrap_or(only);
        if !base.is_empty() {
            vec![base.to_owned()]
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    }
}

/// Returns true if `shred` deletes files (`-u`, `--remove`, `--remove=...`, or cluster with `u`).
fn shred_removes_files(argv: &[String]) -> bool {
    for arg in argv.iter().skip(1) {
        if arg == "--" {
            break;
        }
        if arg == "--remove"
            || arg.starts_with("--remove=")
            || (!arg.starts_with("--") && short_flag_contains(arg, 'u'))
        {
            return true;
        }
    }
    false
}

/// Extracts file operands from `shred`.
fn extract_shred_targets(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut after_dd = false;
    let mut i = 1usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if !after_dd && arg == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && arg.starts_with('-') {
            if matches!(
                arg,
                "-n" | "--iterations" | "-s" | "--size" | "--random-source"
            ) {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if arg != "/dev/null" {
            out.push(arg.to_owned());
        }
        i += 1;
    }
    out
}

/// Returns true if the command extracts an archive (can overwrite `.git/hooks`, `.claude`, etc.).
fn is_archive_extraction_command(cmd0: &str, argv: &[String]) -> bool {
    match cmd0 {
        "tar" | "bsdtar" | "gtar" => {
            // `tar -xzf`, `tar xf`, `tar --extract`, `tar --get`
            argv.iter().skip(1).enumerate().any(|(idx, a)| {
                a == "--extract"
                    || a == "--get"
                    || (!a.starts_with("--") && short_flag_contains(a, 'x'))
                    || (idx == 0
                        && !a.starts_with('-')
                        && a.bytes().all(|b| b.is_ascii_alphanumeric())
                        && a.contains('x'))
            })
        }
        "unzip" => true,
        "cpio" => argv
            .iter()
            .skip(1)
            .any(|a| a == "--extract" || (!a.starts_with("--") && short_flag_contains(a, 'i'))),
        "7z" | "7za" | "7zz" => argv
            .get(1)
            .is_some_and(|sub| matches!(sub.as_str(), "x" | "e")),
        "zstd" | "unzstd" => {
            cmd0 == "unzstd"
                || argv.iter().skip(1).any(|a| {
                    a == "--decompress"
                        || a == "--uncompress"
                        || (!a.starts_with("--") && short_flag_contains(a, 'd'))
                })
        }
        _ => false,
    }
}

/// Extracts write destination paths from known writing commands (`tee`, `cp`, `mv`, `ln`, `install`,
/// `sed -i`, `curl -o`, `wget -O`, `dd of=`, `git log -o`, `sort -o`, `uniq IN OUT`, `touch`,
/// `truncate`, `mkdir`, `mkfifo`, `rsync`, `shred`, `perl -i`, `find -fprint*`/`-fls`, archive
/// extraction target flags `-C`/`-d`/`-o`/`-D`).
fn extract_write_destinations(cmd0: &str, argv: &[String]) -> Vec<String> {
    let mut dests = Vec::new();
    match cmd0 {
        "tee" => {
            let mut after_dd = false;
            for arg in argv.iter().skip(1) {
                if !after_dd && arg == "--" {
                    after_dd = true;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    continue;
                }
                if arg != "/dev/null" {
                    dests.push(arg.clone());
                }
            }
        }
        "cp" | "mv" | "ln" | "install" => {
            let mut after_dd = false;
            let mut target_dir: Option<String> = None;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(arg, "-t" | "--target-directory") {
                        if let Some(d) = argv.get(i + 1) {
                            target_dir = Some(d.clone());
                        }
                        i += 2;
                        continue;
                    }
                    if let Some(d) = arg.strip_prefix("--target-directory=") {
                        target_dir = Some(d.to_owned());
                        i += 1;
                        continue;
                    }
                    if let Some((d, consumed_next)) =
                        extract_clustered_short_opt_value(arg, 't', argv.get(i + 1))
                    {
                        target_dir = Some(d);
                        i += if consumed_next { 2 } else { 1 };
                        continue;
                    }
                    if (cmd0 == "install" && matches!(arg, "-m" | "-o" | "-g" | "-S"))
                        || (matches!(cmd0, "cp" | "mv" | "ln") && matches!(arg, "-S" | "--suffix"))
                    {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            if let Some(d) = target_dir {
                dests.push(d);
            } else if let Some(last) = positional.last() {
                dests.push(last.clone());
            }
            // A hard link (`ln` without `-s`/`--symbolic`) creates a writable alias to its source
            // file(s); treat source operands as write targets too so `ln ~/.zshrc h` is 101!
            if cmd0 == "ln" && !ln_is_symbolic(argv) && positional.len() >= 2 {
                for src in &positional[..positional.len() - 1] {
                    dests.push(src.clone());
                }
            }
        }
        "sort" => {
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if arg == "--" {
                    break;
                }
                if matches!(arg, "-o" | "--output") {
                    if let Some(p) = argv.get(i + 1) {
                        if p != "/dev/null" && p != "-" {
                            dests.push(p.clone());
                        }
                    }
                    i += 2;
                    continue;
                }
                if let Some(p) = arg.strip_prefix("--output=") {
                    if p != "/dev/null" && p != "-" {
                        dests.push(p.to_owned());
                    }
                    i += 1;
                    continue;
                }
                if let Some((p, consumed_next)) =
                    extract_clustered_short_opt_value(arg, 'o', argv.get(i + 1))
                {
                    if p != "/dev/null" && p != "-" {
                        dests.push(p);
                    }
                    i += if consumed_next { 2 } else { 1 };
                    continue;
                }
                i += 1;
            }
        }
        "uniq" => {
            let mut after_dd = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') && arg != "-" {
                    if matches!(
                        arg,
                        "-f" | "-s" | "-w" | "--skip-fields" | "--skip-chars" | "--check-chars"
                    ) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            // `uniq IN OUT`: the second positional operand is the output file.
            if let Some(out_file) = positional.get(1) {
                if out_file != "/dev/null" && out_file != "-" {
                    dests.push(out_file.clone());
                }
            }
        }
        "touch" => {
            let mut after_dd = false;
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(arg, "-d" | "-r" | "-t" | "--date" | "--reference") {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                if arg != "/dev/null" {
                    dests.push(arg.to_owned());
                }
                i += 1;
            }
        }
        "truncate" => {
            let mut after_dd = false;
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(arg, "-s" | "-r" | "--size" | "--reference") {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                if arg != "/dev/null" {
                    dests.push(arg.to_owned());
                }
                i += 1;
            }
        }
        "mkdir" | "mkfifo" => {
            let mut after_dd = false;
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(arg, "-m" | "--mode" | "-Z" | "--context") {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                if arg != "/dev/null" {
                    dests.push(arg.to_owned());
                }
                i += 1;
            }
        }
        "rsync" => {
            let mut after_dd = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(
                        arg,
                        "-e" | "--rsh"
                            | "-T"
                            | "--temp-dir"
                            | "-f"
                            | "--filter"
                            | "--exclude"
                            | "--include"
                            | "--exclude-from"
                            | "--include-from"
                            | "--files-from"
                            | "--chmod"
                            | "--chown"
                            | "--bwlimit"
                            | "--log-file"
                            | "--link-dest"
                            | "--compare-dest"
                            | "--copy-dest"
                            | "--backup-dir"
                            | "--suffix"
                            | "--partial-dir"
                            | "--out-format"
                            | "--port"
                            | "--password-file"
                    ) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            if positional.len() >= 2 {
                if let Some(dst) = positional.last() {
                    // Only route local destinations (not `host:path` or `rsync://...`) through `classify_edit`.
                    let is_remote = dst.starts_with("rsync://")
                        || (dst.contains(':') && !dst.starts_with('/') && !dst.starts_with('~'));
                    if !is_remote && dst != "/dev/null" {
                        dests.push(dst.clone());
                    }
                }
            }
        }
        "shred" => {
            // For `shred -u`, the delete classifier runs as well; still route protected targets
            // (`.claude/settings.json`, `.git/config`, etc.) and non-`-u` overwrites through edit.
            if !shred_removes_files(argv) {
                dests.extend(extract_shred_targets(argv));
            }
        }
        "tar" | "bsdtar" | "gtar" => {
            if is_tar_create(cmd0, argv) {
                if let Some(archive) = parse_tar_file_and_sources(argv).0 {
                    dests.push(archive);
                }
            }
            if !is_tar_list(cmd0, argv) {
                let mut i = 1usize;
                while i < argv.len() {
                    let arg = argv[i].as_str();
                    if arg == "--" {
                        break;
                    }
                    if matches!(arg, "-C" | "--directory") {
                        if let Some(d) = argv.get(i + 1) {
                            dests.push(d.clone());
                        }
                        i += 2;
                        continue;
                    }
                    if let Some(d) = arg.strip_prefix("--directory=") {
                        dests.push(d.to_owned());
                        i += 1;
                        continue;
                    }
                    if let Some((d, consumed_next)) =
                        extract_clustered_short_opt_value(arg, 'C', argv.get(i + 1))
                    {
                        dests.push(d);
                        i += if consumed_next { 2 } else { 1 };
                        continue;
                    }
                    i += 1;
                }
            }
        }
        "zip" => {
            if let Some(out_zip) = parse_zip_output_and_sources(argv).0 {
                if out_zip != "-" && out_zip != "/dev/null" {
                    dests.push(out_zip);
                }
            }
        }
        "unzip" => {
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if arg == "--" {
                    break;
                }
                if let Some((d, consumed_next)) =
                    extract_clustered_short_opt_value(arg, 'd', argv.get(i + 1))
                {
                    dests.push(d);
                    i += if consumed_next { 2 } else { 1 };
                    continue;
                }
                i += 1;
            }
        }
        "7z" | "7za" | "7zz" => {
            for arg in argv.iter().skip(1) {
                if let Some(d) = arg.strip_prefix("-o").filter(|r| !r.is_empty()) {
                    dests.push(d.to_owned());
                }
            }
        }
        "zstd" | "unzstd" => {
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if arg == "--" {
                    break;
                }
                if arg == "--output-dir-flat" || arg == "--output-dir-mirror" {
                    if let Some(d) = argv.get(i + 1) {
                        dests.push(d.clone());
                    }
                    i += 2;
                    continue;
                }
                if let Some((p, consumed_next)) =
                    extract_clustered_short_opt_value(arg, 'o', argv.get(i + 1))
                {
                    if p != "/dev/null" && p != "-" {
                        dests.push(p);
                    }
                    i += if consumed_next { 2 } else { 1 };
                    continue;
                }
                i += 1;
            }
        }
        "cpio" => {
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if matches!(arg, "-D" | "--directory") {
                    if let Some(d) = argv.get(i + 1) {
                        dests.push(d.clone());
                    }
                    i += 2;
                    continue;
                }
                if let Some(d) = arg.strip_prefix("--directory=") {
                    dests.push(d.to_owned());
                }
                i += 1;
            }
        }
        "find" => {
            dests.extend(extract_find_write_targets(argv));
        }
        "perl" if perl_is_in_place(argv) => {
            let mut after_dd = false;
            let mut has_inline_code = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(arg, "-e" | "-E") {
                        has_inline_code = true;
                        i += 2;
                        continue;
                    }
                    if short_flag_contains(arg, 'e') && !arg.starts_with("--") {
                        has_inline_code = true;
                        i += 2;
                        continue;
                    }
                    if matches!(arg, "-I" | "-M" | "-m") {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            let file_start = if has_inline_code { 0 } else { 1 };
            for f in positional.into_iter().skip(file_start) {
                if !f.is_empty() && f != "/dev/null" {
                    dests.push(f);
                }
            }
        }
        "sed" if sed_is_in_place(argv) => {
            let mut after_dd = false;
            let mut has_script_flag = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(arg, "-e" | "-f" | "--expression" | "--file") {
                        has_script_flag = true;
                        i += 2;
                        continue;
                    }
                    if arg.starts_with("-e")
                        || arg.starts_with("-f")
                        || arg.starts_with("--expression=")
                        || arg.starts_with("--file=")
                    {
                        has_script_flag = true;
                        i += 1;
                        continue;
                    }
                    if (arg == "-i"
                        || (!arg.starts_with("--")
                            && arg.ends_with('i')
                            && arg[1..].bytes().all(|b| b.is_ascii_alphabetic())))
                        && argv.get(i + 1).is_some_and(|next| next.is_empty())
                    {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            let file_start = if has_script_flag { 0 } else { 1 };
            for f in positional.into_iter().skip(file_start) {
                if !f.is_empty() {
                    dests.push(f);
                }
            }
        }
        "awk" | "gawk" | "mawk" | "nawk" if awk_is_in_place(argv) => {
            let mut after_dd = false;
            let mut has_prog_file = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') && arg != "-" {
                    if matches!(arg, "-f" | "--file") {
                        has_prog_file = true;
                        i += 2;
                        continue;
                    }
                    if arg.starts_with("-f") || arg.starts_with("--file=") {
                        has_prog_file = true;
                        i += 1;
                        continue;
                    }
                    if matches!(
                        arg,
                        "-F" | "-v" | "-i" | "--include" | "-l" | "--load" | "-e" | "--source"
                    ) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            let file_start = if has_prog_file { 0 } else { 1 };
            for f in positional.into_iter().skip(file_start) {
                if !f.is_empty() && f != "/dev/null" {
                    dests.push(f);
                }
            }
        }
        "curl" => {
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if arg == "--" {
                    break;
                }
                if matches!(arg, "-o" | "--output") {
                    if let Some(p) = argv.get(i + 1) {
                        if p != "/dev/null" && p != "-" {
                            dests.push(p.clone());
                        }
                    }
                    i += 2;
                    continue;
                }
                if let Some(p) = arg.strip_prefix("--output=") {
                    if p != "/dev/null" && p != "-" {
                        dests.push(p.to_owned());
                    }
                    i += 1;
                    continue;
                }
                if let Some((p, consumed_next)) =
                    extract_clustered_short_opt_value(arg, 'o', argv.get(i + 1))
                {
                    if p != "/dev/null" && p != "-" {
                        dests.push(p);
                    }
                    i += if consumed_next { 2 } else { 1 };
                    continue;
                }
                i += 1;
            }
        }
        "wget" => {
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if arg == "--" {
                    break;
                }
                if matches!(
                    arg,
                    "-O" | "--output-document" | "-P" | "--directory-prefix"
                ) {
                    if let Some(p) = argv.get(i + 1) {
                        if p != "/dev/null" && p != "-" {
                            dests.push(p.clone());
                        }
                    }
                    i += 2;
                    continue;
                }
                if let Some(p) = arg
                    .strip_prefix("--output-document=")
                    .or_else(|| arg.strip_prefix("--directory-prefix="))
                {
                    if p != "/dev/null" && p != "-" {
                        dests.push(p.to_owned());
                    }
                    i += 1;
                    continue;
                }
                if let Some((p, consumed_next)) =
                    extract_clustered_short_opt_value(arg, 'O', argv.get(i + 1))
                        .or_else(|| extract_clustered_short_opt_value(arg, 'P', argv.get(i + 1)))
                {
                    if p != "/dev/null" && p != "-" {
                        dests.push(p);
                    }
                    i += if consumed_next { 2 } else { 1 };
                    continue;
                }
                i += 1;
            }
        }
        "dd" => {
            for arg in argv.iter().skip(1) {
                if let Some(p) = arg.strip_prefix("of=") {
                    if !p.is_empty() && p != "/dev/null" {
                        dests.push(p.to_owned());
                    }
                }
            }
        }
        "chmod" | "chown" | "chgrp" | "chflags" => {
            let mut after_dd = false;
            let mut has_reference = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd
                    && arg.starts_with('-')
                    && !(cmd0 == "chmod" && is_chmod_symbolic_mode_flag(arg))
                {
                    if arg == "--reference" {
                        has_reference = true;
                        i += 2;
                        continue;
                    }
                    if arg.starts_with("--reference=") {
                        has_reference = true;
                        i += 1;
                        continue;
                    }
                    if arg == "--from" {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            let start = usize::from(!has_reference);
            for p in positional.into_iter().skip(start) {
                if p != "/dev/null" {
                    dests.push(p);
                }
            }
        }
        "xattr" => {
            let mut mut_skip: Option<usize> = None;
            let mut after_dd = false;
            let mut positional = Vec::new();
            for arg in argv.iter().skip(1) {
                if !after_dd && arg == "--" {
                    after_dd = true;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if !arg.starts_with("--") && short_flag_contains(arg, 'w') {
                        mut_skip = Some(2);
                    } else if !arg.starts_with("--") && short_flag_contains(arg, 'd') {
                        mut_skip = Some(1);
                    } else if !arg.starts_with("--") && short_flag_contains(arg, 'c') {
                        mut_skip = Some(0);
                    }
                    continue;
                }
                positional.push(arg.clone());
            }
            if let Some(skip) = mut_skip {
                for p in positional.into_iter().skip(skip) {
                    if p != "/dev/null" {
                        dests.push(p);
                    }
                }
            }
        }
        "tree" => {
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if arg == "--" {
                    break;
                }
                if arg == "-o" {
                    if let Some(p) = argv.get(i + 1) {
                        if p != "/dev/null" && p != "-" {
                            dests.push(p.clone());
                        }
                    }
                    i += 2;
                    continue;
                }
                if let Some((p, consumed_next)) =
                    extract_clustered_short_opt_value(arg, 'o', argv.get(i + 1))
                {
                    if p != "/dev/null" && p != "-" {
                        dests.push(p);
                    }
                    i += if consumed_next { 2 } else { 1 };
                    continue;
                }
                i += 1;
            }
        }
        "split" => {
            let mut after_dd = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') && arg != "-" {
                    if matches!(
                        arg,
                        "-a" | "-b"
                            | "-C"
                            | "-d"
                            | "-l"
                            | "-n"
                            | "-t"
                            | "--suffix-length"
                            | "--bytes"
                            | "--line-bytes"
                            | "--lines"
                            | "--number"
                            | "--separator"
                            | "--additional-suffix"
                            | "--filter"
                    ) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            if let Some(prefix) = positional.get(1) {
                if prefix != "/dev/null" && prefix != "-" {
                    dests.push(prefix.clone());
                }
            } else {
                // `split <input>` without explicit prefix writes `xaa`, `xab`, ... in cwd.
                dests.push("xaa".to_owned());
            }
        }
        "xxd" if xxd_is_revert(argv) => {
            let mut after_dd = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') && arg != "-" {
                    if matches!(arg, "-c" | "-g" | "-l" | "-o" | "-s") {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            if let Some(out_file) = positional.get(1) {
                if out_file != "/dev/null" && out_file != "-" {
                    dests.push(out_file.clone());
                }
            }
        }
        "git" => {
            dests.extend(extract_git_output_paths(argv));
        }
        _ => {}
    }
    dests
}

/// Extracts output file paths from any `git` subcommand (`--output=<file>`, `--output <file>`,
/// plus `-o <file>` on `log`, `format-patch`, and `archive`).
fn extract_git_output_paths(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let sub = argv.get(1).map(String::as_str).unwrap_or("");
    let allow_short_o = matches!(sub, "log" | "format-patch" | "archive");
    let mut i = 2usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if arg == "--" {
            break;
        }
        if let Some(p) = arg.strip_prefix("--output=") {
            if !p.is_empty() && p != "/dev/null" && p != "-" {
                out.push(p.to_owned());
            }
            i += 1;
            continue;
        }
        if arg == "--output" || (allow_short_o && arg == "-o") {
            if let Some(p) = argv.get(i + 1) {
                if !p.is_empty() && p != "/dev/null" && p != "-" {
                    out.push(p.clone());
                }
            }
            i += 2;
            continue;
        }
        if allow_short_o {
            if let Some(p) = arg.strip_prefix("-o").filter(|r| !r.is_empty()) {
                if p != "/dev/null" && p != "-" {
                    out.push(p.to_owned());
                }
            }
        }
        i += 1;
    }
    out
}

/// Matches a `Bash(...)` rule pattern (without outer `Bash(` and `)`) against a command string.
///
/// Supports:
/// - `prefix:*` (ONLY when `prefix` contains no `*`: matches `prefix` alone or `prefix <args>`)
/// - `" * "` token-gap wildcard (matches zero or more intermediate tokens, so
///   `git commit * --no-verify*` matches both `git commit --no-verify` and `git commit -m x --no-verify`)
/// - `*` and `[0-9]` glob matching.
fn bash_pattern_matches(pattern: &str, command: &str) -> bool {
    let pat = pattern.trim();
    let cmd = command.trim();
    if let Some(prefix) = pat.strip_suffix(":*") {
        if !prefix.contains('*') {
            if cmd == prefix {
                return true;
            }
            return cmd
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('\t'));
        }
    }
    if pat.contains("select") && cmd.to_ascii_lowercase().contains("select") {
        return bash_glob_with_optional_gaps(&pat.to_ascii_lowercase(), &cmd.to_ascii_lowercase());
    }
    bash_glob_with_optional_gaps(pat, cmd)
}

fn bash_glob_with_optional_gaps(pattern: &str, command: &str) -> bool {
    if glob_match(pattern, command) {
        return true;
    }
    if pattern.contains(" * ") {
        let collapsed = pattern.replacen(" * ", " ", 1);
        if bash_glob_with_optional_gaps(&collapsed, command) {
            return true;
        }
    }
    false
}

/// Simple wildcard matcher supporting `*` and `[0-9]` (no regex backtracking DoS).
pub(crate) fn glob_match(pattern: &str, text: &str) -> bool {
    let lit_prefix_end = pattern.find(['*', '[']).unwrap_or(pattern.len());
    if lit_prefix_end > 0 && !text.starts_with(&pattern[..lit_prefix_end]) {
        return false;
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_slice(&p, &t)
}

fn glob_match_slice(p: &[char], t: &[char]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_p: Option<usize> = None;
    let mut star_t: usize = 0;

    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if pi + 4 < p.len()
            && p[pi] == '['
            && p[pi + 2] == '-'
            && p[pi + 4] == ']'
            && t[ti] >= p[pi + 1]
            && t[ti] <= p[pi + 3]
        {
            pi += 5;
            ti += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_p {
            star_t += 1;
            ti = star_t;
            pi = sp + 1;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Path-aware glob matcher supporting `**` (zero or more path segments) and `*` (within segment).
fn path_glob_match(pattern: &str, path: &str) -> bool {
    if path_exceeds_shape_bounds(path) {
        return false;
    }
    let p_segs: Vec<&str> = pattern.split('/').collect();
    let t_segs: Vec<&str> = path.split('/').collect();
    path_segs_match(&p_segs, &t_segs)
}

fn path_segs_match(p: &[&str], t: &[&str]) -> bool {
    match (p.first(), t.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            // `**` matches zero segments OR consumes one segment and stays on `**`.
            path_segs_match(&p[1..], t) || (!t.is_empty() && path_segs_match(p, &t[1..]))
        }
        (Some(ps), Some(ts)) => glob_match(ps, ts) && path_segs_match(&p[1..], &t[1..]),
        (Some(_), None) => false,
        (None, Some(_)) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matrix::shipped_matrix;

    fn test_ctx() -> MatchContext {
        MatchContext::for_run("/workspace/worktrees/run-1")
            .with_project_root("/workspace")
            .with_scratch_root("/workspace/scratch/run-1")
            .with_home_dir("/home/dev")
            .with_test_commands(vec![
                vec!["npm".into(), "test".into()],
                vec!["cargo".into(), "clippy".into()],
            ])
            .with_preview_commands(vec![vec!["npm".into(), "run".into(), "dev".into()]])
            .with_log_fallbacks(false)
    }

    #[test]
    fn table_driven_common_commands_match_v2_actions_and_levels() {
        let m = shipped_matrix();

        struct Case {
            name: &'static str,
            call: ToolCall,
            ctx: MatchContext,
            expected_id: &'static str,
            expected_level: u8,
            expect_elevated: bool,
            expect_fallback: bool,
        }

        let cases = vec![
            // --- Git ---
            Case {
                name: "git status",
                call: ToolCall::Bash {
                    command: "git status".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.read",
                expected_level: 1,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git diff --stat",
                call: ToolCall::Bash {
                    command: "git diff --stat".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.read",
                expected_level: 1,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git branch --list",
                call: ToolCall::Bash {
                    command: "git branch --list".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.read",
                expected_level: 1,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git fetch origin",
                call: ToolCall::Bash {
                    command: "git fetch origin".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.fetch",
                expected_level: 3,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git switch -c fix/x",
                call: ToolCall::Bash {
                    command: "git switch -c fix/x".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.branch.create",
                expected_level: 20,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git commit",
                call: ToolCall::Bash {
                    command: "git commit -m \"fix bug\"".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.commit",
                expected_level: 30,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git commit --no-verify always asks",
                call: ToolCall::Bash {
                    command: "git commit --no-verify -m \"skip\"".into(),
                },
                ctx: test_ctx(),
                expected_id: "checks.skip.local",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "HUSKY=0 git commit always asks",
                call: ToolCall::Bash {
                    command: "HUSKY=0 git commit -m \"skip\"".into(),
                },
                ctx: test_ctx(),
                expected_id: "checks.skip.local",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git branch -d merged",
                call: ToolCall::Bash {
                    command: "git branch -d fix/x".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.branch.delete.local",
                expected_level: 35,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git branch -D unmerged",
                call: ToolCall::Bash {
                    command: "git branch -D experiment".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.branch.delete.local.unmerged",
                expected_level: 55,
                expect_elevated: false,
                expect_fallback: false,
            },
            // --- Push: own vs default vs force ---
            Case {
                name: "git push own branch",
                call: ToolCall::Bash {
                    command: "git push origin tamma/issue-42".into(),
                },
                ctx: test_ctx()
                    .with_fact_bool("branch.owned_by_run", true)
                    .with_fact_bool("branch.is_default", false),
                expected_id: "git.push",
                expected_level: 60,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git push default branch main",
                call: ToolCall::Bash {
                    command: "git push origin main".into(),
                },
                ctx: test_ctx().with_fact_bool("branch.owned_by_run", true),
                expected_id: "git.push.default",
                expected_level: 97,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git push --force-with-lease own branch",
                call: ToolCall::Bash {
                    command: "git push --force-with-lease origin tamma/issue-42".into(),
                },
                ctx: test_ctx()
                    .with_fact_bool("branch.owned_by_run", true)
                    .with_fact_bool("branch.other_authors", false)
                    .with_fact_bool("branch.is_default", false),
                expected_id: "git.push.force.own",
                expected_level: 75,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git push --force-with-lease unknown ownership falls back to shared 101",
                call: ToolCall::Bash {
                    command: "git push --force-with-lease origin feat/x".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.push.force.shared",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git push --force always asks",
                call: ToolCall::Bash {
                    command: "git push --force origin main".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.push.force.shared",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            // --- Merge: non-default vs default vs others ---
            Case {
                name: "gh pr merge non-default branch (own PR)",
                call: ToolCall::Bash {
                    command: "gh pr merge 42 --squash".into(),
                },
                ctx: test_ctx()
                    .with_fact("pr.base", "non_default")
                    .with_fact("pr.author", "run"),
                expected_id: "forge.pr.merge.non_default",
                expected_level: 80,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "gh pr merge default branch (own PR)",
                call: ToolCall::Bash {
                    command: "gh pr merge 42 --squash".into(),
                },
                ctx: test_ctx()
                    .with_fact("pr.base", "default_or_protected")
                    .with_fact("pr.author", "run"),
                expected_id: "forge.pr.merge.default",
                expected_level: 95,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "gh pr merge unknown base defaults to worst-case default_or_protected",
                call: ToolCall::Bash {
                    command: "gh pr merge 42".into(),
                },
                ctx: test_ctx().with_fact("pr.author", "run"),
                expected_id: "forge.pr.merge.default",
                expected_level: 95,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "gh pr merge someone else's PR",
                call: ToolCall::Bash {
                    command: "gh pr merge 42".into(),
                },
                ctx: test_ctx(),
                expected_id: "forge.pr.merge.others",
                expected_level: 97,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "gh pr merge --admin bypasses required checks (101)",
                call: ToolCall::Bash {
                    command: "gh pr merge 42 --admin".into(),
                },
                ctx: test_ctx()
                    .with_fact("pr.base", "non_default")
                    .with_fact("pr.author", "run"),
                expected_id: "checks.bypass.required",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            // --- Package managers ---
            Case {
                name: "npm ci (lockfile install)",
                call: ToolCall::Bash {
                    command: "npm ci".into(),
                },
                ctx: test_ctx(),
                expected_id: "deps.install",
                expected_level: 40,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "cargo fetch (lockfile install)",
                call: ToolCall::Bash {
                    command: "cargo fetch".into(),
                },
                ctx: test_ctx(),
                expected_id: "deps.install",
                expected_level: 40,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "npm install lodash (add dep)",
                call: ToolCall::Bash {
                    command: "npm install lodash".into(),
                },
                ctx: test_ctx(),
                expected_id: "deps.add",
                expected_level: 55,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "cargo add serde (add dep)",
                call: ToolCall::Bash {
                    command: "cargo add serde".into(),
                },
                ctx: test_ctx(),
                expected_id: "deps.add",
                expected_level: 55,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "brew install jq (system package)",
                call: ToolCall::Bash {
                    command: "brew install jq".into(),
                },
                ctx: test_ctx(),
                expected_id: "system.package.install",
                expected_level: 90,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "npm publish private registry",
                call: ToolCall::Bash {
                    command: "npm publish --registry https://npm.acme.internal".into(),
                },
                ctx: test_ctx().with_fact("registry", "private"),
                expected_id: "pkg.publish.private",
                expected_level: 90,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "npm publish public (or unknown registry)",
                call: ToolCall::Bash {
                    command: "npm publish".into(),
                },
                ctx: test_ctx(),
                expected_id: "pkg.publish.public",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            // --- rm inside / outside project ---
            Case {
                name: "rm tracked file inside run folder",
                call: ToolCall::Bash {
                    command: "rm src/old.ts".into(),
                },
                ctx: test_ctx().with_fact_bool("path.tracked", true),
                expected_id: "fs.delete",
                expected_level: 30,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "rm -rf inside run folder",
                call: ToolCall::Bash {
                    command: "rm -rf build/".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.delete.untracked",
                expected_level: 50,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "rm file in project outside run folder",
                call: ToolCall::Bash {
                    command: "rm ../../main-checkout/tmp.txt".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.delete.project_other",
                expected_level: 95,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "rm outside project folder",
                call: ToolCall::Bash {
                    command: "rm -rf /tmp/other".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.delete.outside",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "rm -rf .git deletes repo data",
                call: ToolCall::Bash {
                    command: "rm -rf .git".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.delete.repo_data",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            // --- sudo & wrappers ---
            Case {
                name: "sudo apt-get install jq -> system.package.install (90) + elevated",
                call: ToolCall::Bash {
                    command: "sudo apt-get install -y jq".into(),
                },
                ctx: test_ctx(),
                expected_id: "system.package.install",
                expected_level: 90,
                expect_elevated: true,
                expect_fallback: false,
            },
            Case {
                name: "sudo rm -rf /var/x -> fs.delete.outside (101) + elevated",
                call: ToolCall::Bash {
                    command: "sudo rm -rf /var/x".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.delete.outside",
                expected_level: 101,
                expect_elevated: true,
                expect_fallback: false,
            },
            Case {
                name: "sudo unknown command -> shell.run.elevated (95) + elevated + R3 fallback",
                call: ToolCall::Bash {
                    command: "sudo ./setup.sh".into(),
                },
                ctx: test_ctx(),
                expected_id: "shell.run.elevated",
                expected_level: 95,
                expect_elevated: true,
                expect_fallback: true,
            },
            Case {
                name: "unknown command -> shell.run (85) + R3 fallback",
                call: ToolCall::Bash {
                    command: "python script.py".into(),
                },
                ctx: test_ctx(),
                expected_id: "shell.run",
                expected_level: 85,
                expect_elevated: false,
                expect_fallback: true,
            },
            Case {
                name: "unknown command in verified sandbox -> shell.run.sandboxed (40)",
                call: ToolCall::Bash {
                    command: "python script.py".into(),
                },
                ctx: test_ctx().with_sandbox_verified(true),
                expected_id: "shell.run.sandboxed",
                expected_level: 40,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "confirmed test command -> test.run (30)",
                call: ToolCall::Bash {
                    command: "npm test".into(),
                },
                ctx: test_ctx(),
                expected_id: "test.run",
                expected_level: 30,
                expect_elevated: false,
                expect_fallback: false,
            },
            // --- .env reads & file reads ---
            Case {
                name: "Read(.env) always asks",
                call: ToolCall::Read {
                    path: ".env".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.read.secrets",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "cat .env always asks",
                call: ToolCall::Bash {
                    command: "cat .env".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.read.secrets",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "Read(.env.example) is ordinary fs.read (1)",
                call: ToolCall::Read {
                    path: ".env.example".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.read",
                expected_level: 1,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "Read(src/app.ts) is fs.read (1)",
                call: ToolCall::Read {
                    path: "src/app.ts".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.read",
                expected_level: 1,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "Read(~/.cargo/registry/src/foo.rs) is fs.read.toolchain (20)",
                call: ToolCall::Read {
                    path: "~/.cargo/registry/src/foo.rs".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.read.toolchain",
                expected_level: 20,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "Read(~/notes.txt) is fs.read.outside (90) + R3 fallback",
                call: ToolCall::Read {
                    path: "~/notes.txt".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.read.outside",
                expected_level: 90,
                expect_elevated: false,
                expect_fallback: true,
            },
            Case {
                name: "Edit(src/app.ts) inside run is fs.write (25)",
                call: ToolCall::Edit {
                    path: "src/app.ts".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.write",
                expected_level: 25,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "Edit(.claude/settings.json) is fs.write.agent_permissions (101)",
                call: ToolCall::Edit {
                    path: ".claude/settings.json".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.write.agent_permissions",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "Edit(~/.zshrc) is fs.write.outside (101)",
                call: ToolCall::Edit {
                    path: "~/.zshrc".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.write.outside",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "echo x > /etc/hosts is fs.write.outside (101)",
                call: ToolCall::Bash {
                    command: "echo x > /etc/hosts".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.write.outside",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            // --- Deploy QA vs prod ---
            Case {
                name: "deploy QA stage",
                call: ToolCall::Stage {
                    name: "deploy.qa".into(),
                },
                ctx: test_ctx().with_fact("env", "qa"),
                expected_id: "deploy.qa",
                expected_level: 75,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "deploy prod stage",
                call: ToolCall::Stage {
                    name: "deploy.prod".into(),
                },
                ctx: test_ctx().with_fact("env", "production"),
                expected_id: "deploy.production",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "vercel --prod always asks",
                call: ToolCall::Bash {
                    command: "vercel --prod".into(),
                },
                ctx: test_ctx(),
                expected_id: "deploy.production",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "kubectl logs -n qa -> cloud.read.nonprod (20)",
                call: ToolCall::Bash {
                    command: "kubectl logs deploy/api -n qa".into(),
                },
                ctx: test_ctx(),
                expected_id: "cloud.read.nonprod",
                expected_level: 20,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "kubectl logs -n prod -> cloud.read.production (60)",
                call: ToolCall::Bash {
                    command: "kubectl logs deploy/api -n prod".into(),
                },
                ctx: test_ctx(),
                expected_id: "cloud.read.production",
                expected_level: 60,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "kubectl logs unknown namespace defaults to worst-case production (60)",
                call: ToolCall::Bash {
                    command: "kubectl logs deploy/api".into(),
                },
                ctx: test_ctx(),
                expected_id: "cloud.read.production",
                expected_level: 60,
                expect_elevated: false,
                expect_fallback: false,
            },
            // --- Unclassified MCP fallback ---
            Case {
                name: "unknown MCP tool -> mcp.unclassified (101) + R3 fallback",
                call: ToolCall::Mcp {
                    tool_name: "mcp__acme__do_thing".into(),
                },
                ctx: test_ctx(),
                expected_id: "mcp.unclassified",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: true,
            },
        ];

        for case in cases {
            let got = classify_call(m, &case.ctx, &case.call);
            assert_eq!(
                (got.action_id.as_str(), got.level, got.elevated),
                (case.expected_id, case.expected_level, case.expect_elevated),
                "case `{}` failed: got {:?}",
                case.name,
                got
            );
            assert_eq!(
                got.fallback_hit.is_some(),
                case.expect_fallback,
                "case `{}` R3 fallback_hit mismatch: got {:?}",
                case.name,
                got.fallback_hit
            );
        }
    }

    #[test]
    fn compound_step_takes_highest_level_and_counts_parts() {
        let m = shipped_matrix();
        let ctx = test_ctx()
            .with_fact_bool("branch.owned_by_run", true)
            .with_fact_bool("branch.is_default", false);

        // Compound bash command: git status (1) && git commit (30) && git push (60)
        let cls = classify_call(
            m,
            &ctx,
            &ToolCall::Bash {
                command: "git status && git commit -m \"ok\" && git push origin tamma/x".into(),
            },
        );
        assert_eq!(cls.action_id, "git.push");
        assert_eq!(cls.level, 60);
        assert_eq!(cls.parts, 3);
        assert!(cls.traits.contains(&ActionTrait::Compound));

        // Multi-call step: Read(src/app.ts) (1) + Edit(src/app.ts) (25) + Read(.env) (101)
        let step = classify_step(
            m,
            &ctx,
            &[
                ToolCall::Read {
                    path: "src/app.ts".into(),
                },
                ToolCall::Edit {
                    path: "src/app.ts".into(),
                },
                ToolCall::Read {
                    path: ".env".into(),
                },
            ],
        );
        assert_eq!(step.action_id, "fs.read.secrets");
        assert_eq!(step.level, 101);
        assert_eq!(step.parts, 3);
    }

    #[test]
    fn r3_fallback_hit_contains_only_abstract_shape() {
        let m = shipped_matrix();
        let canary = "SECRET_CANARY_PATH_9911";
        let cls = classify_call(
            m,
            &test_ctx(),
            &ToolCall::Bash {
                command: format!("sudo ./{canary}/run.sh --token {canary}"),
            },
        );
        let hit = cls.fallback_hit.expect("expected R3 fallback hit");
        assert_eq!(hit.action_id, "shell.run.elevated");
        assert!(hit.elevated);
        let serialized = serde_json::to_string(&hit).expect("serialize hit");
        assert!(
            !serialized.contains(canary),
            "R3 fallback log must never contain concrete text: {serialized}"
        );
    }
}
