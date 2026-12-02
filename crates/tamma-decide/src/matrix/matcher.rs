//! Action levels v2 matching engine: facts + `when` evaluation with worst-case fallback,
//! wrapper stripping & `elevated`, `[fallback]` table, compound steps (highest wins),
//! and R3 abstract-only fallback logging.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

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
}

impl Default for MatchContext {
    fn default() -> Self {
        Self {
            run_root: None,
            project_root: None,
            scratch_root: None,
            cwd: None,
            home_dir: default_home_dir(),
            test_commands: Vec::new(),
            preview_commands: Vec::new(),
            sandbox_verified: false,
            facts: FactSet::new(),
            log_fallbacks: true,
        }
    }
}

impl MatchContext {
    pub fn for_run(run_root: impl Into<PathBuf>) -> Self {
        let root = run_root.into();
        Self {
            cwd: Some(root.clone()),
            project_root: Some(root.clone()),
            run_root: Some(root),
            ..Self::default()
        }
    }

    pub fn with_project_root(mut self, project_root: impl Into<PathBuf>) -> Self {
        self.project_root = Some(project_root.into());
        self
    }

    pub fn with_scratch_root(mut self, scratch_root: impl Into<PathBuf>) -> Self {
        self.scratch_root = Some(scratch_root.into());
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn with_home_dir(mut self, home: impl Into<PathBuf>) -> Self {
        self.home_dir = Some(home.into());
        self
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
pub fn classify_call_with(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    call: &ToolCall,
    resolver: &dyn LevelResolver,
) -> Classification {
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

/// Normalizes a path logically without requiring it to exist on disk, expanding leading `~/`.
fn resolve_logical_path(raw: &str, cwd: Option<&Path>, home: Option<&Path>) -> PathBuf {
    let trimmed = raw.trim();
    let expanded = if trimmed == "~" {
        home.map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("~"))
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(h) = home {
            h.join(rest)
        } else {
            PathBuf::from(trimmed)
        }
    } else {
        let p = Path::new(trimmed);
        if p.is_absolute() {
            p.to_path_buf()
        } else if let Some(base) = cwd {
            base.join(p)
        } else {
            p.to_path_buf()
        }
    };
    normalize_path(&expanded)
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

/// Computes `path.scope` (`run` | `project` | `outside`) from `MatchContext` roots.
/// If `run_root` and `project_root` are both unset, returns `None` (so `[facts]` worst-case
/// `"outside"` applies).
fn infer_path_scope(resolved: &Path, ctx: &MatchContext) -> Option<&'static str> {
    let run_root = ctx.run_root.as_deref().map(normalize_path);
    let project_root = ctx
        .project_root
        .as_deref()
        .map(normalize_path)
        .or_else(|| run_root.clone());
    let scratch_root = ctx.scratch_root.as_deref().map(normalize_path);

    if let Some(ref sr) = scratch_root {
        if resolved.starts_with(sr) {
            return Some("run");
        }
    }
    if let Some(ref rr) = run_root {
        if resolved.starts_with(rr) {
            return Some("run");
        }
    }
    if let Some(ref pr) = project_root {
        if resolved.starts_with(pr) {
            return Some("project");
        }
        return Some("outside");
    }
    None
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
fn path_rule_matches(pattern: &str, raw_path: &str, resolved: &Path, ctx: &MatchContext) -> bool {
    let resolved_slash = resolved.to_string_lossy().replace('\\', "/");
    let raw_slash = raw_path.trim().replace('\\', "/");

    // Relative path inside run_root or project_root (for rules like `Edit(.claude/**)`, `Read(**/.env)`).
    let rel_to_run = ctx.run_root.as_deref().map(normalize_path).and_then(|rr| {
        resolved
            .strip_prefix(&rr)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
    });
    let rel_to_project = ctx
        .project_root
        .as_deref()
        .map(normalize_path)
        .and_then(|pr| {
            resolved
                .strip_prefix(&pr)
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
        });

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
        return path_glob_match(&abs_pat, &resolved_slash) || path_glob_match(&abs_pat, &raw_slash);
    }

    // Tilde home prefix (`~/.cargo/registry/**`, `~/.ssh/**`).
    if let Some(rest) = pat.strip_prefix("~/") {
        if raw_slash.starts_with("~/") && path_glob_match(&pat, &raw_slash) {
            return true;
        }
        if let Some(ref home) = ctx.home_dir {
            let home_s = normalize_path(home).to_string_lossy().replace('\\', "/");
            let expanded_pat = format!("{}/{}", home_s.trim_end_matches('/'), rest);
            if path_glob_match(&expanded_pat, &resolved_slash) {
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
    if pat.starts_with("**/") && path_glob_match(&pat, &resolved_slash) {
        return true;
    }
    path_glob_match(&pat, &raw_slash)
}

fn classify_read(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    raw_path: &str,
    resolver: &dyn LevelResolver,
) -> Classification {
    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    let resolved = resolve_logical_path(raw_path, cwd, ctx.home_dir.as_deref());
    let mut facts = ctx.facts.clone();
    if !facts.contains_key("path.scope") {
        if let Some(scope) = infer_path_scope(&resolved, ctx) {
            facts.set("path.scope", scope);
        }
    }
    let is_env_example =
        is_env_example_file(raw_path) || is_env_example_file(&resolved.to_string_lossy());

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
            if path_rule_matches(inner, raw_path, &resolved, ctx)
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

fn classify_edit(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    raw_path: &str,
    resolver: &dyn LevelResolver,
) -> Classification {
    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    let resolved = resolve_logical_path(raw_path, cwd, ctx.home_dir.as_deref());
    let mut facts = ctx.facts.clone();
    if !facts.contains_key("path.scope") {
        if let Some(scope) = infer_path_scope(&resolved, ctx) {
            facts.set("path.scope", scope);
        }
    }
    let scope_is_outside = facts.get("path.scope") == Some("outside")
        || (!facts.contains_key("path.scope") && infer_path_scope(&resolved, ctx).is_none());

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
            if path_rule_matches(inner, raw_path, &resolved, ctx)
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

/// Wrapper-stripping result for a single shell command segment.
struct StrippedCommand {
    inner: String,
    argv: Vec<String>,
    elevated: bool,
    opaque: bool,
    opaque_inner_script: Option<String>,
    saw_nohup: bool,
}

fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn strip_wrappers(matrix: &ActionMatrix, segment: &str) -> StrippedCommand {
    let trimmed = segment.trim();
    let argv = shlex::split(trimmed)
        .unwrap_or_else(|| trimmed.split_whitespace().map(str::to_owned).collect());
    if argv.is_empty() {
        return StrippedCommand {
            inner: String::new(),
            argv: Vec::new(),
            elevated: false,
            opaque: false,
            opaque_inner_script: None,
            saw_nohup: false,
        };
    }

    let strip_set: BTreeSet<&str> = matrix.wrappers.strip.iter().map(String::as_str).collect();
    let elevate_set: BTreeSet<&str> = matrix.wrappers.elevate.iter().map(String::as_str).collect();

    let mut i = 0;
    let mut elevated = false;
    let mut saw_nohup = false;

    while i < argv.len() {
        let word = argv[i].as_str();
        // Leading KEY=VAL assignment (unless it's the only token).
        if is_env_assignment(word) && i + 1 < argv.len() {
            i += 1;
            continue;
        }
        let base = word.rsplit(['/', '\\']).next().unwrap_or(word);

        // `su -c "<cmd>"`
        if base == "su" && elevate_set.contains("su -c") {
            let mut j = i + 1;
            let mut script: Option<String> = None;
            while j < argv.len() {
                if argv[j] == "-c" {
                    if let Some(cmd) = argv.get(j + 1) {
                        script = Some(cmd.clone());
                    }
                    break;
                }
                j += 1;
            }
            if let Some(cmd) = script {
                let sub = strip_wrappers(matrix, &cmd);
                return StrippedCommand {
                    elevated: true,
                    saw_nohup: saw_nohup || sub.saw_nohup,
                    ..sub
                };
            }
        }

        if elevate_set.contains(base) {
            elevated = true;
            i += 1;
            while i < argv.len() && (argv[i].starts_with('-') || is_env_assignment(&argv[i])) {
                let flag = argv[i].as_str();
                i += 1;
                if matches!(flag, "-u" | "-g" | "-C" | "-h" | "-p" | "-r" | "-t" | "-U")
                    && i < argv.len()
                {
                    i += 1;
                }
            }
            continue;
        }

        if strip_set.contains(base) {
            // Bare `env` (no inner command after flags/assignments) is NOT a wrapper — it dumps
            // environment variables (`fs.read.secrets`, 101).
            if base == "env" {
                let mut probe = i + 1;
                while probe < argv.len()
                    && (argv[probe].starts_with('-') || is_env_assignment(&argv[probe]))
                {
                    let flag = argv[probe].as_str();
                    probe += 1;
                    if matches!(flag, "-u" | "-C" | "-S") && probe < argv.len() {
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

    // Detect opaque wrappers (`sh -c`, `bash -c`, `eval`, `xargs`, `npx`, `docker exec`, `ssh`).
    let mut opaque = false;
    let mut opaque_inner_script = None;
    if let Some(first) = rest
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
    {
        let second = rest.get(1).map(String::as_str);
        match (first, second) {
            ("sh" | "bash" | "zsh" | "dash", _) => {
                for j in 1..rest.len() {
                    if matches!(rest[j].as_str(), "-c" | "-lc" | "-xc") {
                        opaque = true;
                        opaque_inner_script = rest.get(j + 1).cloned();
                        break;
                    }
                }
            }
            ("eval" | "xargs" | "npx" | "ssh", _) => {
                opaque = true;
            }
            ("docker", Some("exec")) => {
                opaque = true;
            }
            _ => {}
        }
    }

    let inner = rest
        .iter()
        .map(|a| {
            if a.contains(' ') || a.contains('\t') {
                format!("\"{a}\"")
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");

    StrippedCommand {
        inner,
        argv: rest,
        elevated,
        opaque,
        opaque_inner_script,
        saw_nohup,
    }
}

/// Splits a shell command into top-level segments separated by `;`, `&&`, `||`, `|`, or `\n`
/// outside quotes, recording whether each segment is a downstream pipe stage (`is_pipe_rhs`).
fn split_shell_segments(command: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let bytes = command.as_bytes();
    let mut start = 0usize;
    let mut quote: Option<u8> = None;
    let mut is_pipe_rhs = false;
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
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        match b {
            b'\'' | b'"' => {
                quote = Some(b);
                i += 1;
            }
            b';' | b'\n' => {
                let seg = command[start..i].trim();
                if !seg.is_empty() {
                    out.push((seg.to_owned(), is_pipe_rhs));
                }
                is_pipe_rhs = false;
                i += 1;
                start = i;
            }
            b'|' => {
                let seg = command[start..i].trim();
                if !seg.is_empty() {
                    out.push((seg.to_owned(), is_pipe_rhs));
                }
                if bytes.get(i + 1) == Some(&b'|') {
                    is_pipe_rhs = false;
                    i += 2;
                } else {
                    is_pipe_rhs = true;
                    i += 1;
                }
                start = i;
            }
            b'&' if bytes.get(i + 1) == Some(&b'&') => {
                let seg = command[start..i].trim();
                if !seg.is_empty() {
                    out.push((seg.to_owned(), is_pipe_rhs));
                }
                is_pipe_rhs = false;
                i += 2;
                start = i;
            }
            _ => i += 1,
        }
    }
    let tail = command[start..].trim();
    if !tail.is_empty() {
        out.push((tail.to_owned(), is_pipe_rhs));
    }
    out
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

/// Extracts output redirection targets (`>`, `>>`, `1>`, `&>`) excluding `/dev/null` and `2>&1`,
/// returning `(cleaned_segment, redirect_targets)`.
fn extract_output_redirects(segment: &str) -> (String, Vec<String>) {
    let tokens = shlex::split(segment)
        .unwrap_or_else(|| segment.split_whitespace().map(str::to_owned).collect());
    let mut kept = Vec::new();
    let mut targets = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if matches!(tok, "2>&1" | ">/dev/null" | "2>/dev/null" | "&>/dev/null") {
            i += 1;
            continue;
        }
        if matches!(tok, ">" | ">>" | "1>" | "1>>" | "2>" | "2>>" | "&>" | "&>>") {
            if let Some(target) = tokens.get(i + 1) {
                if target != "/dev/null" && !target.starts_with('&') {
                    targets.push(target.clone());
                }
                i += 2;
                continue;
            }
        }
        if let Some(target) = tok
            .strip_prefix(">>")
            .or_else(|| tok.strip_prefix("1>>"))
            .or_else(|| tok.strip_prefix("2>>"))
            .or_else(|| tok.strip_prefix("&>>"))
            .or_else(|| tok.strip_prefix("1>"))
            .or_else(|| tok.strip_prefix("2>"))
            .or_else(|| tok.strip_prefix("&>"))
            .or_else(|| tok.strip_prefix('>'))
        {
            if !target.is_empty() && target != "/dev/null" && !target.starts_with('&') {
                targets.push(target.to_owned());
                i += 1;
                continue;
            }
        }
        kept.push(tokens[i].clone());
        i += 1;
    }
    let cleaned = kept
        .iter()
        .map(|a| {
            if a.contains(' ') || a.contains('\t') {
                format!("\"{a}\"")
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    (cleaned, targets)
}

fn classify_bash(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    command: &str,
    resolver: &dyn LevelResolver,
) -> Classification {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return bash_fallback(matrix, ctx, resolver, false, false, 0, 1);
    }

    let mut best: Option<Classification> = None;
    let mut consider = |c: Classification| {
        if best.as_ref().is_none_or(|b| c.level > b.level) {
            best = Some(c);
        }
    };

    // Whole-command patterns that span pipes or backgrounding (e.g. `curl ... | sh`, `... &`,
    // `HUSKY=0 ...`, `bash <(curl ...)`).
    if let Some(whole) = match_whole_bash_rules(matrix, ctx, trimmed, resolver) {
        consider(whole);
    }

    let segments = split_shell_segments(trimmed);
    let mut current_ctx = ctx.clone();
    current_ctx.log_fallbacks = false;
    let mut part_count: u16 = 0;
    let mut any_elevated = false;
    let mut any_opaque = false;
    let mut total_unknown: u16 = 0;

    for (seg, is_pipe_rhs) in &segments {
        let seg_trimmed = seg.trim().trim_end_matches('&').trim();
        if seg_trimmed.is_empty() {
            continue;
        }
        // Track `cd <dir>` across compound segments so subsequent paths resolve against it.
        if let Some(tokens) = shlex::split(seg_trimmed) {
            if tokens.len() == 2 && tokens[0] == "cd" {
                let cwd = current_ctx
                    .cwd
                    .as_deref()
                    .or(current_ctx.run_root.as_deref());
                let next_dir =
                    resolve_logical_path(&tokens[1], cwd, current_ctx.home_dir.as_deref());
                current_ctx.cwd = Some(next_dir);
                continue;
            }
        }

        part_count = part_count.saturating_add(1);
        let seg_cls =
            classify_bash_segment(matrix, &current_ctx, seg_trimmed, *is_pipe_rhs, resolver);
        any_elevated |= seg_cls.elevated;
        any_opaque |= seg_cls.opaque_wrapper;
        total_unknown = total_unknown.saturating_add(seg_cls.facts_unknown);
        consider(seg_cls);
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
                || inner.contains("<(");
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

fn classify_bash_segment(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    segment: &str,
    is_pipe_rhs: bool,
    resolver: &dyn LevelResolver,
) -> Classification {
    let (cleaned_seg, redirect_targets) = extract_output_redirects(segment);
    let stripped = strip_wrappers(matrix, &cleaned_seg);

    // A pure stdin-only read filter on the right-hand side of a pipe (`| sort -u`, `| uniq -c`)
    // touches no files and counts as `fs.read` (1) when there are no output redirections.
    if is_pipe_rhs
        && redirect_targets.is_empty()
        && !stripped.elevated
        && !stripped.opaque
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

    // Any output redirection writes to its target file (e.g. `echo x > /etc/hosts` -> `fs.write.outside`).
    for target in &redirect_targets {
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

    // Confirmed test/lint/preview commands from MatchContext.
    if !stripped.argv.is_empty() {
        if ctx.test_commands.iter().any(|c| c == &stripped.argv) {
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
        if ctx.preview_commands.iter().any(|c| c == &stripped.argv) {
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

    // Opaque wrapper (`sh -c`, `bash -c`, `eval`, `xargs`, `npx`, `docker exec`, `ssh`):
    // floor is at least the Bash fallback, plus anything higher matched directly or inside `-c`.
    if stripped.opaque {
        let floor = bash_fallback(matrix, ctx, resolver, stripped.elevated, true, 0, 1);
        consider(floor);
        if let Some(ref script) = stripped.opaque_inner_script {
            let mut inner_cls = classify_bash(matrix, ctx, script, resolver);
            inner_cls.elevated |= stripped.elevated;
            inner_cls.opaque_wrapper = true;
            if inner_cls.elevated {
                inner_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(inner_cls);
        }
    }

    let inner = stripped.inner.as_str();
    let argv = &stripped.argv;
    let cmd0 = argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
        .unwrap_or("");

    // Infer command-specific facts (never overriding caller-supplied facts).
    let mut facts = ctx.facts.clone();
    if ctx.sandbox_verified && !facts.contains_key("sandbox") {
        facts.set("sandbox", "verified");
    }
    infer_bash_facts(cmd0, argv, ctx, &mut facts);

    // Special path-inspection for file-read commands (`cat`, `head`, `tail`, `ls`, `rg`, `grep`, `find`, `wc`).
    if matches!(
        cmd0,
        "cat" | "head" | "tail" | "ls" | "rg" | "grep" | "find" | "wc"
    ) {
        let path_args = extract_read_command_paths(cmd0, argv);
        let mut worst_scope: Option<&str> = None;
        for p in &path_args {
            let read_cls = classify_read(matrix, ctx, p, resolver);
            if read_cls.level > 1 {
                let mut elevated_read = read_cls;
                elevated_read.elevated |= stripped.elevated;
                if elevated_read.elevated {
                    elevated_read.traits.insert(ActionTrait::Elevated);
                }
                consider(elevated_read);
            }
            let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
            let resolved = resolve_logical_path(p, cwd, ctx.home_dir.as_deref());
            if let Some(sc) = infer_path_scope(&resolved, ctx) {
                worst_scope = Some(worse_path_scope(worst_scope, sc));
            }
        }
        if !facts.contains_key("path.scope") {
            if let Some(sc) = worst_scope {
                facts.set("path.scope", sc);
            } else if path_args.is_empty() {
                // e.g. bare `ls` or `ls -la` operates in cwd.
                if let Some(cwd) = ctx.cwd.as_deref().or(ctx.run_root.as_deref()) {
                    if let Some(sc) = infer_path_scope(&normalize_path(cwd), ctx) {
                        facts.set("path.scope", sc);
                    }
                }
            }
        }
    }

    // Special check for `git log --output=FILE` / `git log -o FILE` (matrix note on `git.read`).
    if cmd0 == "git" && argv.get(1).map(String::as_str) == Some("log") {
        if let Some(out_file) = git_log_output_path(argv) {
            consider(classify_edit(matrix, ctx, &out_file, resolver));
        }
    }

    // Special check for `rm` on an untracked single file inside `run` (`fs.delete.untracked`, 50).
    if cmd0 == "rm"
        && facts.get("path.scope") == Some("run")
        && facts.get("path.tracked") == Some("false")
    {
        if let Some(act) = matrix.action_by_id("fs.delete.untracked") {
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

    // Evaluate all matrix `Bash(...)` rules against the unwrapped inner command (and raw segment for HUSKY=0).
    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    let is_git_push_force_with_lease = cmd0 == "git"
        && argv.get(1).map(String::as_str) == Some("push")
        && argv.iter().any(|a| a.starts_with("--force-with-lease"))
        && !argv.iter().any(|a| a == "--force" || a == "-f");
    let is_git_commit_amend = cmd0 == "git"
        && argv.get(1).map(String::as_str) == Some("commit")
        && argv.iter().any(|a| a == "--amend");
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
        && argv[2..]
            .iter()
            .any(|a| matches!(a.as_str(), "-d" | "-D" | "--delete"));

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
            // ONLY when no more specific rule matches (so `rm -rf /outside` inside a sandbox check
            // never gets masked, and unknown commands in a verified sandbox become `shell.run.sandboxed`).
            if pattern == "*" {
                continue;
            }
            // Prevent `git.branch.create` (`Bash(git branch *)`) from matching read-only listing or delete.
            if action.id == "git.branch.create" && (is_git_branch_readonly || is_git_branch_delete)
            {
                continue;
            }
            // Prevent plain `git.commit` (30) from masking `git commit --amend` when pushed/unknown.
            if action.id == "git.commit" && is_git_commit_amend {
                continue;
            }
            // Prevent `Bash(git push * --force*)` on `git.push.force.shared` from matching
            // `--force-with-lease` directly (if `git.push.force.own`'s `when` fails, we fall back
            // to `git.push.force.shared` below!).
            if action.id == "git.push.force.shared"
                && is_git_push_force_with_lease
                && pattern.contains("--force")
            {
                continue;
            }

            let expanded_pat = expand_bash_template(pattern, ctx);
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

    // Read-only `git branch` with no args (or `-a`/`-v`/`--show-current`) is `git.read` (1).
    if is_git_branch_readonly && candidates.is_empty() {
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

    best.unwrap_or_else(|| {
        bash_fallback(
            matrix,
            ctx,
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

/// Infers deterministic syntactic facts from argv without overriding caller-supplied facts.
fn infer_bash_facts(cmd0: &str, argv: &[String], ctx: &MatchContext, facts: &mut FactSet) {
    // 1. `rm` / `rmdir` / `find ... -delete`: infer worst `path.scope` from path operands.
    if matches!(cmd0, "rm" | "rmdir") && !facts.contains_key("path.scope") {
        let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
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
            let resolved = resolve_logical_path(arg, cwd, ctx.home_dir.as_deref());
            if let Some(sc) = infer_path_scope(&resolved, ctx) {
                worst = Some(worse_path_scope(worst, sc));
            }
        }
        if let Some(sc) = worst {
            facts.set("path.scope", sc);
        }
    }

    // 2. `git` subcommands: infer syntactic flags (`push.force`, `branch.is_default`,
    //    `git.config.scope`, `worktree.dirty`).
    if cmd0 == "git" {
        match argv.get(1).map(String::as_str) {
            Some("push") => {
                let has_force = argv.iter().skip(2).any(|a| {
                    a == "-f"
                        || a == "--force"
                        || a.starts_with("--force-with-lease")
                        || a.starts_with('+')
                });
                if !facts.contains_key("push.force") {
                    facts.set("push.force", if has_force { "true" } else { "false" });
                }
                let targets_default = argv.iter().skip(2).any(|a| {
                    matches!(
                        a.as_str(),
                        "main"
                            | "master"
                            | "HEAD:main"
                            | "HEAD:master"
                            | "refs/heads/main"
                            | "refs/heads/master"
                    ) || a.ends_with(":main")
                        || a.ends_with(":master")
                });
                if targets_default && !facts.contains_key("branch.is_default") {
                    facts.set("branch.is_default", "true");
                }
            }
            Some("config") => {
                if !facts.contains_key("git.config.scope") {
                    let is_global = argv
                        .iter()
                        .skip(2)
                        .any(|a| matches!(a.as_str(), "--global" | "--system"));
                    let is_local = argv.iter().skip(2).any(|a| a == "--local");
                    if is_global {
                        facts.set("git.config.scope", "global");
                    } else if is_local || !argv.iter().skip(2).any(|a| a.starts_with("--")) {
                        // `git config user.email x@y.z` without `--global`/`--system` is local.
                        facts.set("git.config.scope", "local");
                    }
                }
            }
            Some("branch") => {
                if !facts.contains_key("branch.merged") {
                    if argv.iter().skip(2).any(|a| a == "-D") {
                        facts.set("branch.merged", "false");
                    } else if argv.iter().skip(2).any(|a| a == "-d") {
                        // `git branch -d` itself refuses unmerged branches.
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

    // 3. `curl` / `wget`: infer `request.body = none` when no POST/data flags are passed.
    if cmd0 == "curl" && !facts.contains_key("request.body") {
        let has_send_flag = argv.iter().skip(1).any(|a| {
            matches!(
                a.as_str(),
                "-d" | "--data"
                    | "--data-raw"
                    | "--data-binary"
                    | "--data-urlencode"
                    | "-F"
                    | "--form"
                    | "-T"
                    | "--upload-file"
            ) || a.starts_with("--data")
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

    // 4. `docker run`: infer `container.privileged` & `mounts.outside_project` from flags.
    if matches!(cmd0, "docker" | "podman") && argv.get(1).map(String::as_str) == Some("run") {
        let privileged = argv.iter().any(|a| a == "--privileged");
        if !facts.contains_key("container.privileged") {
            facts.set(
                "container.privileged",
                if privileged { "true" } else { "false" },
            );
        }
        if !facts.contains_key("mounts.outside_project") {
            let mut outside = false;
            let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
            for i in 2..argv.len() {
                let host_mount = if matches!(argv[i].as_str(), "-v" | "--volume") {
                    argv.get(i + 1)
                        .and_then(|spec| spec.split(':').next())
                        .map(str::to_owned)
                } else if let Some(rest) = argv[i].strip_prefix("--volume=") {
                    rest.split(':').next().map(str::to_owned)
                } else {
                    None
                };
                if let Some(host_path) = host_mount {
                    if host_path == "$PWD" || host_path == "${PWD}" {
                        continue;
                    }
                    let resolved = resolve_logical_path(&host_path, cwd, ctx.home_dir.as_deref());
                    if infer_path_scope(&resolved, ctx) != Some("run") {
                        outside = true;
                    }
                }
            }
            facts.set(
                "mounts.outside_project",
                if outside { "true" } else { "false" },
            );
        }
    }

    // 5. `vercel --prod` / `fly deploy` / `kubectl ... -n <ns>`: infer `env` from flags when obvious.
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

    // 6. `gh pr create` / `gh pr review` / `gh pr close` / `gh repo create`:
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

fn extract_read_command_paths(cmd0: &str, argv: &[String]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut after_dd = false;
    let mut skip_next = false;
    let mut skipped_pattern = !matches!(cmd0, "grep" | "rg");

    for arg in argv.iter().skip(1) {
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
                arg.as_str(),
                "-n" | "-c"
                    | "-e"
                    | "-f"
                    | "-m"
                    | "-A"
                    | "-B"
                    | "-C"
                    | "-g"
                    | "-t"
                    | "-T"
                    | "--glob"
                    | "--type"
                    | "-maxdepth"
                    | "-mindepth"
                    | "-name"
                    | "-iname"
                    | "-path"
                    | "-type"
            ) {
                if matches!(arg.as_str(), "-e" | "-f") {
                    skipped_pattern = true;
                }
                skip_next = true;
            }
            continue;
        }
        if !skipped_pattern {
            skipped_pattern = true;
            continue;
        }
        paths.push(arg.clone());
    }
    paths
}

fn git_log_output_path(argv: &[String]) -> Option<String> {
    for i in 2..argv.len() {
        if let Some(p) = argv[i].strip_prefix("--output=") {
            return Some(p.to_owned());
        }
        if matches!(argv[i].as_str(), "--output" | "-o") {
            return argv.get(i + 1).cloned();
        }
    }
    None
}

/// Matches a `Bash(...)` rule pattern (without outer `Bash(` and `)`) against a command string.
///
/// Supports:
/// - `prefix:*` (matches `prefix` alone or `prefix <args>`)
/// - `" * "` token-gap wildcard (matches zero or more intermediate tokens, so
///   `git commit * --no-verify*` matches both `git commit --no-verify` and `git commit -m x --no-verify`)
/// - `*` and `[0-9]` glob matching.
fn bash_pattern_matches(pattern: &str, command: &str) -> bool {
    let pat = pattern.trim();
    let cmd = command.trim();
    if let Some(prefix) = pat.strip_suffix(":*") {
        if cmd == prefix {
            return true;
        }
        return cmd
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('\t'));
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
