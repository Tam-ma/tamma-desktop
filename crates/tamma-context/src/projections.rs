//! Incremental versioned projections and cross-session recall (`Global-Context` CQRS pattern).
//!
//! Builds five on-demand materialized views per `(project, thread_key)` directly from Store B's
//! immutable segments:
//!
//! - `context-snapshot.json` — resumable working state (prompts, size-aware tool calls,
//!   files modified, agents, provider switches, progressive summarization >100 KiB)
//! - `decisions.json` — prompt/turn -> tool call -> pass/fail outcome chains
//! - `files-touched.json` — deduplicated files read/written/edited with sequence numbers
//! - `timeline.json` — compact chronological summary
//! - `summary.json` — high-level stats, providers/models used, active state
//!
//! Each projection carries `_projection_version` and `_last_sequence`. On read, only records
//! with `seq > _last_sequence` are replayed; version mismatches or explicit `rebuild` trigger
//! a clean rebuild from `seq = 1`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::Result;
use crate::perms;
use crate::record::Record;

/// Bumped whenever projection schemas change (triggers automatic full rebuild from segments).
pub const PROJECTION_VERSION: u32 = 1;
/// Tool output length above which size-aware summarization condenses the entry.
const LARGE_TOOL_OUTPUT_BYTES: usize = 2 * 1024;
/// Progressive summarization trigger on serialized `context-snapshot.json` (100 KiB).
const PROGRESSIVE_SUMMARY_BYTES: usize = 100 * 1024;
/// Maximum ancestor depth walked during session/thread chain recall.
pub const MAX_CHAIN_DEPTH: usize = 10;

/// The 5 incremental projection types (`Global-Context` parity).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectionKind {
    ContextSnapshot,
    Decisions,
    FilesTouched,
    Timeline,
    Summary,
}

impl ProjectionKind {
    pub fn file_name(self) -> &'static str {
        match self {
            ProjectionKind::ContextSnapshot => "context-snapshot.json",
            ProjectionKind::Decisions => "decisions.json",
            ProjectionKind::FilesTouched => "files-touched.json",
            ProjectionKind::Timeline => "timeline.json",
            ProjectionKind::Summary => "summary.json",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "context" | "context-snapshot" | "context_snapshot" => {
                Some(ProjectionKind::ContextSnapshot)
            }
            "decisions" => Some(ProjectionKind::Decisions),
            "files" | "files-touched" | "files_touched" => Some(ProjectionKind::FilesTouched),
            "timeline" => Some(ProjectionKind::Timeline),
            "summary" => Some(ProjectionKind::Summary),
            _ => None,
        }
    }
}

/// Query for [`crate::ContextStore::recall`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallQuery {
    pub project_id: String,
    /// Specific thread key (`t:<id>` or `w:<wf>`), or `None` to recall the latest active thread.
    #[serde(default)]
    pub thread_key: Option<String>,
    /// Follow parent/preceding threads up to [`MAX_CHAIN_DEPTH`] with tiered compression.
    #[serde(default = "default_true")]
    pub include_parent: bool,
    /// `"markdown"` (default) or `"json"`.
    #[serde(default = "default_markdown")]
    pub format: String,
}

fn default_true() -> bool {
    true
}

fn default_markdown() -> String {
    "markdown".to_owned()
}

/// Output of [`crate::ContextStore::recall`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallResult {
    pub project_id: String,
    pub thread_key: Option<String>,
    pub chain: Vec<RecallChainEntry>,
    pub markdown: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallChainEntry {
    pub depth: usize,
    pub detail: String,
    pub thread_key: String,
    pub snapshot: Option<ContextSnapshot>,
    pub decisions: Option<DecisionsProjection>,
    pub summary: Option<SummaryProjection>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionMeta {
    pub thread_key: String,
    pub workflow_id: Option<String>,
    pub stage_id: Option<String>,
    pub started_at_ms: i64,
    pub last_at_ms: i64,
    pub record_count: u64,
    pub providers_used: Vec<String>,
    pub models_used: Vec<String>,
    #[serde(default)]
    pub last_provider: Option<String>,
    #[serde(default)]
    pub last_model: Option<String>,
    pub parent_thread_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptEntry {
    pub seq: u64,
    pub at_ms: i64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallEntry {
    pub seq: u64,
    pub at_ms: i64,
    pub tool_name: String,
    pub input_summary: String,
    pub output_summary: Option<String>,
    pub success: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileTouchEntry {
    pub path: String,
    pub operations: Vec<String>,
    pub first_seq: u64,
    pub last_seq: u64,
    pub last_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentTurnEntry {
    pub seq: u64,
    pub at_ms: i64,
    pub turn_id: Option<String>,
    pub stage_id: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub status: String,
    pub output_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderSwitchEntry {
    pub seq: u64,
    pub at_ms: i64,
    pub from_provider: String,
    pub to_provider: String,
    pub from_model: Option<String>,
    pub to_model: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LastState {
    pub last_user_prompt: Option<String>,
    pub last_tool_call: Option<String>,
    pub last_output_summary: Option<String>,
    pub working_on: Option<String>,
}

/// Resumable working-state projection (`context-snapshot.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextSnapshot {
    pub _projection_version: u32,
    pub _last_sequence: u64,
    pub _rebuilt_at_ms: i64,
    pub project_id: String,
    pub session: SessionMeta,
    pub prompts: Vec<PromptEntry>,
    pub key_tool_calls: Vec<ToolCallEntry>,
    pub files_modified: Vec<FileTouchEntry>,
    pub agents: Vec<AgentTurnEntry>,
    pub provider_switches: Vec<ProviderSwitchEntry>,
    pub last_state: LastState,
    pub compacted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionGroup {
    pub group_id: usize,
    pub seq: u64,
    pub at_ms: i64,
    pub prompt: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub actions: Vec<ToolCallEntry>,
    pub outcome_summary: String,
    pub all_succeeded: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DecisionStats {
    pub total_groups: usize,
    pub total_actions: usize,
    pub failed_actions: usize,
}

/// Intent -> action -> outcome chains (`decisions.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DecisionsProjection {
    pub _projection_version: u32,
    pub _last_sequence: u64,
    pub _rebuilt_at_ms: i64,
    pub project_id: String,
    pub thread_key: String,
    pub groups: Vec<DecisionGroup>,
    pub stats: DecisionStats,
}

/// Deduplicated file operation index (`files-touched.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FilesTouchedProjection {
    pub _projection_version: u32,
    pub _last_sequence: u64,
    pub _rebuilt_at_ms: i64,
    pub project_id: String,
    pub thread_key: String,
    pub files: Vec<FileTouchEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimelineEntry {
    pub seq: u64,
    pub at_ms: i64,
    pub kind: String,
    pub stage_id: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub summary: String,
}

/// Chronological event summary (`timeline.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TimelineProjection {
    pub _projection_version: u32,
    pub _last_sequence: u64,
    pub _rebuilt_at_ms: i64,
    pub project_id: String,
    pub thread_key: String,
    pub entries: Vec<TimelineEntry>,
}

/// Condensed session overview (`summary.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SummaryProjection {
    pub _projection_version: u32,
    pub _last_sequence: u64,
    pub _rebuilt_at_ms: i64,
    pub project_id: String,
    pub thread_key: String,
    pub workflow_id: Option<String>,
    #[serde(default)]
    pub parent_thread_key: Option<String>,
    pub record_count: u64,
    pub providers_used: Vec<String>,
    pub models_used: Vec<String>,
    #[serde(default)]
    pub files_touched: Vec<String>,
    pub files_touched_count: usize,
    pub tool_calls_count: usize,
    pub failed_tool_calls: usize,
    pub working_on: Option<String>,
    pub last_output_summary: Option<String>,
    pub started_at_ms: i64,
    pub last_at_ms: i64,
}

/// Loads an existing projection JSON if its `_projection_version` matches and it deserializes
/// cleanly into the concrete projection type for `kind`.
pub(crate) fn load_cached(path: &Path, kind: ProjectionKind) -> Option<(u64, Value)> {
    let raw = std::fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let ver = val.get("_projection_version").and_then(Value::as_u64)?;
    if ver != u64::from(PROJECTION_VERSION) {
        return None;
    }
    let valid = match kind {
        ProjectionKind::ContextSnapshot => {
            serde_json::from_value::<ContextSnapshot>(val.clone()).is_ok()
        }
        ProjectionKind::Decisions => {
            serde_json::from_value::<DecisionsProjection>(val.clone()).is_ok()
        }
        ProjectionKind::FilesTouched => {
            serde_json::from_value::<FilesTouchedProjection>(val.clone()).is_ok()
        }
        ProjectionKind::Timeline => {
            serde_json::from_value::<TimelineProjection>(val.clone()).is_ok()
        }
        ProjectionKind::Summary => serde_json::from_value::<SummaryProjection>(val.clone()).is_ok(),
    };
    if !valid {
        return None;
    }
    let last_seq = val
        .get("_last_sequence")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Some((last_seq, val))
}

/// Persists a projection JSON atomically under `<project_dir>/projections/<thread_dir>/`.
pub(crate) fn save_cached(tmp_path: &Path, dir: &Path, file_name: &str, val: &Value) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(val)?;
    perms::write_atomic(tmp_path, dir, file_name, &bytes)
}

/// Folds incremental `records` into `existing` (or fresh state) for `kind`.
pub(crate) fn apply_projection(
    project_id: &str,
    thread_key: &str,
    kind: ProjectionKind,
    existing: Option<Value>,
    records: &[Record],
    now_ms: i64,
) -> Value {
    match kind {
        ProjectionKind::ContextSnapshot => {
            let mut state: ContextSnapshot = existing
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_else(|| ContextSnapshot {
                    _projection_version: PROJECTION_VERSION,
                    project_id: project_id.to_owned(),
                    session: SessionMeta {
                        thread_key: thread_key.to_owned(),
                        ..SessionMeta::default()
                    },
                    ..ContextSnapshot::default()
                });
            fold_context_snapshot(&mut state, records, now_ms);
            serde_json::to_value(state).unwrap_or_else(|_| json!({}))
        }
        ProjectionKind::Decisions => {
            let mut state: DecisionsProjection = existing
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_else(|| DecisionsProjection {
                    _projection_version: PROJECTION_VERSION,
                    project_id: project_id.to_owned(),
                    thread_key: thread_key.to_owned(),
                    ..DecisionsProjection::default()
                });
            fold_decisions(&mut state, records, now_ms);
            serde_json::to_value(state).unwrap_or_else(|_| json!({}))
        }
        ProjectionKind::FilesTouched => {
            let mut state: FilesTouchedProjection = existing
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_else(|| FilesTouchedProjection {
                    _projection_version: PROJECTION_VERSION,
                    project_id: project_id.to_owned(),
                    thread_key: thread_key.to_owned(),
                    ..FilesTouchedProjection::default()
                });
            fold_files_touched(&mut state, records, now_ms);
            serde_json::to_value(state).unwrap_or_else(|_| json!({}))
        }
        ProjectionKind::Timeline => {
            let mut state: TimelineProjection = existing
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_else(|| TimelineProjection {
                    _projection_version: PROJECTION_VERSION,
                    project_id: project_id.to_owned(),
                    thread_key: thread_key.to_owned(),
                    ..TimelineProjection::default()
                });
            fold_timeline(&mut state, records, now_ms);
            serde_json::to_value(state).unwrap_or_else(|_| json!({}))
        }
        ProjectionKind::Summary => {
            let mut state: SummaryProjection = existing
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_else(|| SummaryProjection {
                    _projection_version: PROJECTION_VERSION,
                    project_id: project_id.to_owned(),
                    thread_key: thread_key.to_owned(),
                    ..SummaryProjection::default()
                });
            fold_summary(&mut state, records, now_ms);
            serde_json::to_value(state).unwrap_or_else(|_| json!({}))
        }
    }
}

fn fold_context_snapshot(state: &mut ContextSnapshot, records: &[Record], now_ms: i64) {
    let mut files_map: BTreeMap<String, FileTouchEntry> = state
        .files_modified
        .drain(..)
        .map(|f| (f.path.clone(), f))
        .collect();
    let mut last_provider = state
        .session
        .last_provider
        .clone()
        .or_else(|| state.session.providers_used.last().cloned());
    let mut last_model = state
        .session
        .last_model
        .clone()
        .or_else(|| state.session.models_used.last().cloned());

    for rec in records {
        state._last_sequence = state._last_sequence.max(rec.seq);
        state.session.record_count += 1;
        if state.session.started_at_ms == 0 || rec.at_ms < state.session.started_at_ms {
            state.session.started_at_ms = rec.at_ms;
        }
        state.session.last_at_ms = state.session.last_at_ms.max(rec.at_ms);
        if state.session.workflow_id.is_none() {
            state.session.workflow_id = rec.workflow_id.clone();
        }
        if rec.stage_id.is_some() {
            state.session.stage_id = rec.stage_id.clone();
        }
        if state.session.parent_thread_key.is_none() {
            state.session.parent_thread_key = rec
                .data
                .get("parent_thread_key")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        if let Some(provider) = &rec.provider_instance_id {
            if let Some(prev) = &last_provider {
                if prev != provider {
                    state.provider_switches.push(ProviderSwitchEntry {
                        seq: rec.seq,
                        at_ms: rec.at_ms,
                        from_provider: prev.clone(),
                        to_provider: provider.clone(),
                        from_model: last_model.clone(),
                        to_model: rec.model.clone(),
                    });
                }
            }
            if !state.session.providers_used.contains(provider) {
                state.session.providers_used.push(provider.clone());
            }
            last_provider = Some(provider.clone());
        }
        if let Some(model) = &rec.model {
            if !state.session.models_used.contains(model) {
                state.session.models_used.push(model.clone());
            }
            last_model = Some(model.clone());
        }

        if let Some(prompt) = extract_prompt(&rec.data) {
            state.prompts.push(PromptEntry {
                seq: rec.seq,
                at_ms: rec.at_ms,
                text: truncate_chars(&prompt, 800),
            });
            state.last_state.last_user_prompt = Some(truncate_chars(&prompt, 500));
            state.last_state.working_on = Some(truncate_chars(&prompt, 200));
        }

        for tc in extract_tool_calls(rec) {
            state.last_state.last_tool_call =
                Some(format!("{}: {}", tc.tool_name, tc.input_summary));
            state.key_tool_calls.push(tc);
        }

        for (path, op) in extract_file_ops(&rec.data) {
            record_file_touch(&mut files_map, &path, &op, rec.seq, rec.at_ms);
        }

        let output_summary = extract_output_summary(&rec.data);
        if !output_summary.is_empty() {
            state.last_state.last_output_summary = Some(truncate_chars(&output_summary, 400));
        }
        let status = rec
            .data
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("completed")
            .to_owned();
        state.agents.push(AgentTurnEntry {
            seq: rec.seq,
            at_ms: rec.at_ms,
            turn_id: rec.turn_id.clone(),
            stage_id: rec.stage_id.clone(),
            provider: rec.provider_instance_id.clone(),
            model: rec.model.clone(),
            status,
            output_summary: truncate_chars(&output_summary, 300),
        });
    }

    state.session.last_provider = last_provider;
    state.session.last_model = last_model;
    let mut files: Vec<FileTouchEntry> = files_map.into_values().collect();
    files.sort_by_key(|a| std::cmp::Reverse(a.last_seq));
    state.files_modified = files;
    state._projection_version = PROJECTION_VERSION;
    state._rebuilt_at_ms = now_ms;

    // Progressive summarization when snapshot exceeds 100 KiB.
    if serde_json::to_vec(state).is_ok_and(|b| b.len() > PROGRESSIVE_SUMMARY_BYTES) {
        state.compacted = true;
        if state.prompts.len() > 25 {
            let keep = state.prompts.len() - 25;
            state.prompts.drain(..keep);
        }
        if state.key_tool_calls.len() > 60 {
            let keep = state.key_tool_calls.len() - 60;
            state.key_tool_calls.drain(..keep);
        }
        if state.agents.len() > 40 {
            let keep = state.agents.len() - 40;
            state.agents.drain(..keep);
        }
    }
}

fn fold_decisions(state: &mut DecisionsProjection, records: &[Record], now_ms: i64) {
    for rec in records {
        state._last_sequence = state._last_sequence.max(rec.seq);
        let prompt = extract_prompt(&rec.data).unwrap_or_else(|| {
            rec.stage_id
                .clone()
                .unwrap_or_else(|| format!("turn {}", rec.seq))
        });
        let actions = extract_tool_calls(rec);
        let failed = actions.iter().filter(|a| a.success == Some(false)).count();
        let all_succeeded = failed == 0
            && rec.data.get("status").and_then(Value::as_str) != Some("failed")
            && rec.data.get("error").is_none_or(Value::is_null);
        let outcome = extract_output_summary(&rec.data);
        state.stats.total_groups += 1;
        state.stats.total_actions += actions.len();
        state.stats.failed_actions += failed;
        let group_id = state.stats.total_groups;
        state.groups.push(DecisionGroup {
            group_id,
            seq: rec.seq,
            at_ms: rec.at_ms,
            prompt: truncate_chars(&prompt, 400),
            provider: rec.provider_instance_id.clone(),
            model: rec.model.clone(),
            actions,
            outcome_summary: truncate_chars(&outcome, 300),
            all_succeeded,
        });
    }
    state._projection_version = PROJECTION_VERSION;
    state._rebuilt_at_ms = now_ms;
}

fn fold_files_touched(state: &mut FilesTouchedProjection, records: &[Record], now_ms: i64) {
    let mut map: BTreeMap<String, FileTouchEntry> =
        state.files.drain(..).map(|f| (f.path.clone(), f)).collect();
    for rec in records {
        state._last_sequence = state._last_sequence.max(rec.seq);
        for (path, op) in extract_file_ops(&rec.data) {
            record_file_touch(&mut map, &path, &op, rec.seq, rec.at_ms);
        }
    }
    let mut files: Vec<FileTouchEntry> = map.into_values().collect();
    files.sort_by_key(|a| std::cmp::Reverse(a.last_seq));
    state.files = files;
    state._projection_version = PROJECTION_VERSION;
    state._rebuilt_at_ms = now_ms;
}

fn fold_timeline(state: &mut TimelineProjection, records: &[Record], now_ms: i64) {
    for rec in records {
        state._last_sequence = state._last_sequence.max(rec.seq);
        let out = extract_output_summary(&rec.data);
        let summary = if !out.is_empty() {
            truncate_chars(&out, 200)
        } else if let Some(p) = extract_prompt(&rec.data) {
            truncate_chars(&p, 200)
        } else {
            rec.kind.clone()
        };
        state.entries.push(TimelineEntry {
            seq: rec.seq,
            at_ms: rec.at_ms,
            kind: rec.kind.clone(),
            stage_id: rec.stage_id.clone(),
            provider: rec.provider_instance_id.clone(),
            model: rec.model.clone(),
            summary,
        });
    }
    state._projection_version = PROJECTION_VERSION;
    state._rebuilt_at_ms = now_ms;
}

fn fold_summary(state: &mut SummaryProjection, records: &[Record], now_ms: i64) {
    let mut files: BTreeSet<String> = state.files_touched.iter().cloned().collect();
    for rec in records {
        state._last_sequence = state._last_sequence.max(rec.seq);
        state.record_count += 1;
        if state.started_at_ms == 0 || rec.at_ms < state.started_at_ms {
            state.started_at_ms = rec.at_ms;
        }
        state.last_at_ms = state.last_at_ms.max(rec.at_ms);
        if state.workflow_id.is_none() {
            state.workflow_id = rec.workflow_id.clone();
        }
        if state.parent_thread_key.is_none() {
            state.parent_thread_key = rec
                .data
                .get("parent_thread_key")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        if let Some(p) = &rec.provider_instance_id {
            if !state.providers_used.contains(p) {
                state.providers_used.push(p.clone());
            }
        }
        if let Some(m) = &rec.model {
            if !state.models_used.contains(m) {
                state.models_used.push(m.clone());
            }
        }
        let tcs = extract_tool_calls(rec);
        state.tool_calls_count += tcs.len();
        state.failed_tool_calls += tcs.iter().filter(|t| t.success == Some(false)).count();
        for (path, _) in extract_file_ops(&rec.data) {
            files.insert(path);
        }
        if let Some(prompt) = extract_prompt(&rec.data) {
            state.working_on = Some(truncate_chars(&prompt, 200));
        }
        let out = extract_output_summary(&rec.data);
        if !out.is_empty() {
            state.last_output_summary = Some(truncate_chars(&out, 300));
        }
    }
    state.files_touched_count = state.files_touched_count.max(files.len());
    state.files_touched = files.into_iter().take(256).collect();
    state._projection_version = PROJECTION_VERSION;
    state._rebuilt_at_ms = now_ms;
}

/// Formats a [`RecallResult`]'s chain into readable tiered Markdown (current = full,
/// parent = compact, grandparent+ = one-liner), matching `Global-Context`'s `session_chain.sh`.
pub fn format_recall_markdown(project_id: &str, chain: &[RecallChainEntry]) -> String {
    use std::fmt::Write as _;
    if chain.is_empty() {
        return format!("No stored context found for project `{project_id}`.");
    }
    let mut out = String::new();
    let _ = writeln!(out, "## Context Recovery (`{project_id}`)\n");
    for entry in chain {
        match entry.depth {
            0 => {
                let _ = writeln!(out, "### Current Session (`{}`)", entry.thread_key);
                if let Some(snap) = &entry.snapshot {
                    if !snap.session.providers_used.is_empty() {
                        let _ = writeln!(
                            out,
                            "- **Providers:** {} | **Models:** {}",
                            snap.session.providers_used.join(", "),
                            snap.session.models_used.join(", ")
                        );
                    }
                    if let Some(w) = &snap.last_state.working_on {
                        let _ = writeln!(out, "- **Working on:** {w}");
                    }
                    if let Some(last_out) = &snap.last_state.last_output_summary {
                        let _ = writeln!(out, "- **Latest outcome:** {last_out}");
                    }
                    if !snap.files_modified.is_empty() {
                        let _ = writeln!(out, "\n#### Files Touched");
                        for f in snap.files_modified.iter().take(20) {
                            let _ = writeln!(out, "- `{}` ({})", f.path, f.operations.join(", "));
                        }
                    }
                    if !snap.provider_switches.is_empty() {
                        let _ = writeln!(out, "\n#### Provider Switches");
                        for sw in &snap.provider_switches {
                            let _ = writeln!(
                                out,
                                "- `{}` → `{}` (seq {})",
                                sw.from_provider, sw.to_provider, sw.seq
                            );
                        }
                    }
                }
                if let Some(dec) = &entry.decisions {
                    if !dec.groups.is_empty() {
                        let _ = writeln!(out, "\n#### Key Decisions & Outcomes");
                        for g in dec.groups.iter().rev().take(8).rev() {
                            let mark = if g.all_succeeded { "ok" } else { "failed" };
                            let _ = writeln!(
                                out,
                                "- [{}] **{}** — {}",
                                mark,
                                truncate_chars(&g.prompt, 120),
                                truncate_chars(&g.outcome_summary, 180)
                            );
                        }
                    }
                }
                out.push('\n');
            }
            1 => {
                let _ = writeln!(out, "---\n### Previous Session (`{}`)", entry.thread_key);
                if let Some(sum) = &entry.summary {
                    if let Some(w) = &sum.working_on {
                        let _ = writeln!(out, "- **Task:** {w}");
                    }
                    if let Some(last) = &sum.last_output_summary {
                        let _ = writeln!(out, "- **Result:** {last}");
                    }
                    let _ = writeln!(
                        out,
                        "- **Stats:** {} turns, {} tool calls ({} failed), {} files touched",
                        sum.record_count,
                        sum.tool_calls_count,
                        sum.failed_tool_calls,
                        sum.files_touched_count
                    );
                }
                out.push('\n');
            }
            d => {
                if let Some(sum) = &entry.summary {
                    let task = sum.working_on.as_deref().unwrap_or("(no prompt)");
                    let _ = writeln!(
                        out,
                        "- **Earlier session (depth {d}, `{}`):** {} ({} turns, {} files)",
                        entry.thread_key,
                        truncate_chars(task, 100),
                        sum.record_count,
                        sum.files_touched_count
                    );
                }
            }
        }
    }
    out
}

/// Checks cycle-safe traversal for parent/previous thread keys.
///
/// Follows an explicit `parent_hint` first; otherwise only walks earlier stage threads
/// belonging to the same workflow (`w:<workflow_id>...`), never jumping across unrelated
/// workflows or threads.
pub(crate) fn next_chain_key(
    current: &str,
    parent_hint: Option<&str>,
    ordered_threads: &[String],
    visited: &HashSet<String>,
) -> Option<String> {
    if let Some(p) = parent_hint {
        if !p.is_empty() && !visited.contains(p) {
            return Some(p.to_owned());
        }
    }
    let wf_prefix = workflow_prefix(current)?;
    let pos = ordered_threads.iter().position(|k| k == current)?;
    ordered_threads[pos + 1..]
        .iter()
        .find(|k| !visited.contains(*k) && workflow_prefix(k) == Some(wf_prefix))
        .cloned()
}

fn workflow_prefix(thread_key: &str) -> Option<&str> {
    let rest = thread_key.strip_prefix("w:")?;
    let wf = rest.split_once(':').map_or(rest, |(w, _)| w);
    if wf.is_empty() {
        None
    } else {
        Some(wf)
    }
}

fn value_text(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        let t = s.trim();
        if !t.is_empty() {
            return Some(t.to_owned());
        }
    }
    if let Some(head) = v.get("head").and_then(Value::as_str) {
        let t = head.trim();
        if !t.is_empty() {
            return Some(t.to_owned());
        }
    }
    None
}

fn extract_prompt(data: &Value) -> Option<String> {
    for key in ["prompt", "input", "request"] {
        if let Some(s) = data.get(key).and_then(value_text) {
            return Some(s);
        }
    }
    None
}

fn extract_output_summary(data: &Value) -> String {
    for key in ["output", "text", "summary", "result", "error"] {
        if let Some(v) = data.get(key) {
            if let Some(s) = value_text(v) {
                return summarize_if_large(&s);
            }
            if let Some(nested) = v
                .get("output")
                .or_else(|| v.get("message"))
                .and_then(value_text)
            {
                return summarize_if_large(&nested);
            }
        }
    }
    String::new()
}

fn extract_tool_calls(rec: &Record) -> Vec<ToolCallEntry> {
    let mut out: Vec<ToolCallEntry> = Vec::new();
    let mut by_call_id: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    if let Some(calls) = rec.data.get("tool_calls").and_then(Value::as_array) {
        for c in calls.iter().take(128) {
            let call_id = c
                .get("call_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let ev_type = c.get("type").and_then(Value::as_str);
            let output_summary = c
                .get("output_summary")
                .or_else(|| c.get("output"))
                .or_else(|| c.get("result"))
                .or_else(|| c.get("error"))
                .filter(|v| !v.is_null())
                .map(|v| summarize_if_large(&compact_json(v)));
            let success = c
                .get("success")
                .and_then(Value::as_bool)
                .or_else(|| c.get("is_error").and_then(Value::as_bool).map(|e| !e))
                .or_else(|| {
                    c.get("status")
                        .and_then(Value::as_str)
                        .map(|s| s == "completed" || s == "ok")
                });
            if ev_type == Some("tool_call_completed") {
                if let Some(cid) = call_id.as_deref() {
                    if let Some(&idx) = by_call_id.get(cid) {
                        if let Some(existing) = out.get_mut(idx) {
                            if output_summary.is_some() {
                                existing.output_summary = output_summary;
                            }
                            if success.is_some() {
                                existing.success = success;
                            }
                            continue;
                        }
                    }
                }
            }
            let name = c
                .get("tool_name")
                .or_else(|| c.get("name"))
                .or_else(|| c.get("tool"))
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_owned();
            let input_summary = c
                .get("input_summary")
                .or_else(|| c.get("input"))
                .or_else(|| c.get("args"))
                .map(compact_json)
                .unwrap_or_default();
            let idx = out.len();
            out.push(ToolCallEntry {
                seq: rec.seq,
                at_ms: rec.at_ms,
                tool_name: name,
                input_summary: truncate_chars(&input_summary, 200),
                output_summary,
                success,
            });
            if let Some(cid) = call_id {
                by_call_id.entry(cid).or_insert(idx);
            }
        }
    }
    out
}

fn extract_file_ops(data: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(files) = data.get("files_changed").and_then(Value::as_array) {
        for f in files {
            if let Some(s) = f.as_str() {
                let path = s.trim();
                if !path.is_empty() {
                    out.push((path.to_owned(), "edit".to_owned()));
                }
            }
        }
    }
    if let Some(calls) = data.get("tool_calls").and_then(Value::as_array) {
        for c in calls {
            let name = c
                .get("tool_name")
                .or_else(|| c.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            let op = if matches!(name.as_str(), "write" | "write_file" | "create_file") {
                Some("write")
            } else if matches!(name.as_str(), "edit" | "edit_file" | "apply_patch") {
                Some("edit")
            } else if matches!(name.as_str(), "read" | "read_file") {
                Some("read")
            } else {
                None
            };
            if let Some(op) = op {
                let input = c.get("input").or_else(|| c.get("args"));
                let path = input
                    .and_then(|i| {
                        i.get("file_path")
                            .or_else(|| i.get("path"))
                            .or_else(|| i.get("Path"))
                    })
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|p| !p.is_empty());
                if let Some(path) = path {
                    out.push((path.to_owned(), op.to_owned()));
                }
            }
        }
    }
    out
}

fn record_file_touch(
    map: &mut BTreeMap<String, FileTouchEntry>,
    path: &str,
    op: &str,
    seq: u64,
    at_ms: i64,
) {
    let entry = map
        .entry(path.to_owned())
        .or_insert_with(|| FileTouchEntry {
            path: path.to_owned(),
            operations: Vec::new(),
            first_seq: seq,
            last_seq: seq,
            last_at_ms: at_ms,
        });
    if !entry.operations.iter().any(|existing| existing == op) {
        entry.operations.push(op.to_owned());
    }
    entry.first_seq = entry.first_seq.min(seq);
    entry.last_seq = entry.last_seq.max(seq);
    entry.last_at_ms = entry.last_at_ms.max(at_ms);
}

fn summarize_if_large(text: &str) -> String {
    if text.len() <= LARGE_TOOL_OUTPUT_BYTES {
        return truncate_chars(text, 400);
    }
    let lines = text.lines().count();
    let head = truncate_chars(text, 240);
    format!("{head}… [{} bytes, {} lines]", text.len(), lines)
}

fn compact_json(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let mut s: String = trimmed.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}
