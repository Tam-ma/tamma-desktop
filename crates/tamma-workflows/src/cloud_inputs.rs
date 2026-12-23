//! The inputs of a Tamma AI issue-cycle step that runs on this computer.
//!
//! The server sees a step's output only as a hash, so the server's brief for a later step
//! cannot carry it. Each step's output is kept here instead (on this computer only, in the
//! workflow store), and every later step gets what its role needs from it: the plan, the test
//! spec, the review to answer, its own earlier review. The request, the person's answers and
//! the approved requirements reach every step, settled or not. What a step gets is checked
//! against [`crate::inputs::needs`] and recorded as `WORKFLOW.INPUTS.RECORDED` (ids, kinds
//! and counts only).

use serde::{Deserialize, Serialize};

use crate::engine::WorkflowRow;
use crate::error::Result;
use crate::inputs::{self, InputKind, InputSet};
use crate::Workflows;

const SCOPE: &str = "cloud.steps";
const EVICTED_SCOPE: &str = "cloud.steps.evicted";
const CHILD_READS_SCOPE: &str = "cloud.child_reads";
const CHILD_RESULTS_SCOPE: &str = "cloud.child_results";
const CUT_MARKER: &str = "\n…[cut]";
/// The definition the issue-cycle steps are checked and recorded against.
pub const DEFINITION: &str = "desktop-issue-cycle";
/// The most step outputs kept per work run (the newest).
pub const MAX_STEPS: usize = 32;
/// The most of one step output kept.
pub const MAX_TEXT: usize = 64 * 1024;
/// The most stage ids a step may list in `reads_stages`.
pub const MAX_READS_STAGES: usize = 8;
/// The most of a diff or a check output one step gets.
const MAX_LIVE: usize = 48 * 1024;
/// Cap on evicted run/stage tombstones kept per workflow row.
const MAX_EVICTED_RUNS: usize = 64;
const MAX_EVICTED_STAGES_PER_RUN: usize = 64;
/// The most child runs that read their caller's stages per work run. A full table refuses the
/// next child rather than drop a link, which would let that child run without them.
const MAX_CHILD_LINKS: usize = 256;
/// The code of a child refused because [`MAX_CHILD_LINKS`] children of this work run already
/// read their caller's stages.
pub const CHILD_LINKS_FULL: &str = "INPUTS.CHILD_LINKS_FULL";
/// The code of a step stopped because the child flow links or results kept for its work run
/// cannot be read: it never runs as though nothing were kept.
pub const CHILD_STATE_UNREADABLE: &str = "INPUTS.CHILD_STATE_UNREADABLE";
/// The role a person's local answer is kept under (`answer_stays_local`).
pub const LOCAL_ANSWER_ROLE: &str = "user";
/// The role a child flow's result is kept under, in its caller's run.
pub const CHILD_RESULT_ROLE: &str = "child_flow";
/// The most `for_each` stage results kept while their children run, per work row (the
/// newest). One dropped early leaves its earlier targets missing, so the result is incomplete.
const MAX_FOR_EACH_RESULTS: usize = 16;

/// The stages of its caller a child run reads (`SubWorkflowSpawn.reads_stages`), and the
/// target list entry a `for_each` child is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ChildLink {
    child_run_id: String,
    parent_run_id: String,
    stages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    item: Option<ChildItem>,
}

/// The entry of its caller's target list a `for_each` child run is for. It stays on this
/// computer and reaches every model step of the child as data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildItem {
    /// `N` of `target-N`, from 0.
    pub index: usize,
    /// How many entries the list holds.
    pub total: usize,
    /// The target id (`target-N`).
    pub id: String,
    pub text: String,
}

/// The children's results of one `for_each` stage, by target, while the stage's answers
/// start them (one per answer in `sequential` mode).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ForEachResult {
    parent_run_id: String,
    stage_id: String,
    /// The attempt of the stage the parts are from.
    step_seq: u32,
    total: usize,
    parts: Vec<TargetPart>,
}

/// What one target's child left: its output, or why there is none.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct TargetPart {
    index: usize,
    text: String,
    /// No output: `text` says why.
    missing: bool,
    cut: bool,
}

/// The list kept under `scope` for the work row `workflow_id`, empty when nothing is. One that
/// cannot be read is an error: a step never goes on as though nothing were kept, and nothing
/// writes over it. Only the scope and the kind of error are logged.
fn kept_list<T: serde::de::DeserializeOwned>(
    conn: &rusqlite::Connection,
    scope: &str,
    workflow_id: &str,
) -> Result<Vec<T>> {
    let Some(raw) = inputs::kept_raw(conn, scope, workflow_id)? else {
        return Ok(Vec::new());
    };
    serde_json::from_str(&raw).map_err(|e| {
        tracing::warn!(scope, kind = ?e.classify(), "kept child flow state cannot be read");
        crate::error::WorkflowError::coded(
            tamma_core::ErrorCode::Internal,
            CHILD_STATE_UNREADABLE,
            format!("the kept {scope} cannot be read"),
        )
    })
}

/// A stage's result is kept from the children it started; it started at least one.
fn no_children() -> crate::error::WorkflowError {
    crate::error::WorkflowError::coded(
        tamma_core::ErrorCode::InvalidParams,
        inputs::INVALID_READS_STAGES,
        "a child flow stage's result needs the children it started",
    )
}

/// The section a `for_each` work step gets for the target it is for: the heading, then the
/// entry fenced as data, so text in it cannot close the fence or pass for an instruction.
pub fn target_section(index: usize, total: usize, id: &str, text: &str) -> String {
    section("Current target", index, total, id, text)
}

/// The section every model step of a `for_each` child flow gets for the entry of its caller's
/// list the child is for, fenced as [`target_section`] fences a work step's. Its heading
/// differs, so a child's own `for_each` work step tells the two apart.
pub fn child_target_section(index: usize, total: usize, id: &str, text: &str) -> String {
    section("Current target of this child flow", index, total, id, text)
}

fn section(heading: &str, index: usize, total: usize, id: &str, text: &str) -> String {
    format!(
        "{heading} ({} of {total}, id {id}):\n{}",
        index + 1,
        inputs::fenced("tamma-target", text, MAX_TEXT)
    )
}

/// Where one stage a step reads is looked up: its own run, or its caller's.
struct Read<'a> {
    run_id: &'a str,
    stage: &'a str,
    callers: bool,
}

impl Read<'_> {
    /// The name the input set records: the caller's stages are `caller@<stage>`. A stage id
    /// never holds `@`, so no stage of the step's own run has that name.
    fn name(&self) -> String {
        if self.callers {
            format!("caller@{}", self.stage)
        } else {
            self.stage.to_owned()
        }
    }

    fn title(&self) -> String {
        if self.callers {
            format!("Output of the calling flow's stage '{}'", self.stage)
        } else {
            format!("Output of earlier stage '{}'", self.stage)
        }
    }
}

/// One step output kept on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptStep {
    /// The Brain run id that produced this output (empty on legacy rows written before
    /// `reads_stages`). Explicit `reads_stages` matches only outputs from the current `run_id`.
    #[serde(default)]
    pub run_id: String,
    pub role: String,
    pub stage_id: String,
    pub step_seq: u32,
    pub text: String,
    /// True when the original step output exceeded [`MAX_TEXT`] and was truncated when stored.
    #[serde(default)]
    pub truncated: bool,
    /// Exact lowercase 64-hex SHA-256 digest of the original (untruncated) step output text.
    /// Empty on legacy rows written before plan-hash binding; use [`KeptStep::effective_sha256`].
    #[serde(default)]
    pub sha256: String,
}

impl KeptStep {
    /// True when the stored step output was truncated (either recorded explicitly or carrying
    /// the legacy truncation marker).
    pub fn is_truncated(&self) -> bool {
        self.truncated || self.text.ends_with(CUT_MARKER)
    }

    /// Returns the stored SHA-256 of the original output when present, or computes it from
    /// `self.text` for legacy rows written before `sha256` was recorded.
    pub fn effective_sha256(&self) -> String {
        if self.sha256.len() == 64
            && self
                .sha256
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            self.sha256.clone()
        } else {
            crate::requirements::stages::sha256_hex(self.text.as_bytes())
        }
    }

    /// Recomputes the SHA-256 of `self.text` for an untruncated row and verifies any stored
    /// `sha256` matches it. Fails closed (`None`) if the row is truncated or if the stored
    /// digest disagrees with the live text.
    pub fn verified_untruncated_sha256(&self) -> Option<String> {
        if self.is_truncated() {
            return None;
        }
        let live = crate::requirements::stages::sha256_hex(self.text.as_bytes());
        if !self.sha256.is_empty() && self.sha256 != live {
            return None;
        }
        Some(live)
    }
}

/// What a step runs as, and what only the executor holds right now: the change and Tamma's
/// own check output of it.
#[derive(Debug, Clone, Copy)]
pub struct CloudStep<'a> {
    /// The role the step runs as (`planner`, `tester`, `implementer`, `repairer`, `reviewer`,
    /// `researcher`, `devops`, etc.).
    pub role: &'a str,
    pub stage_id: &'a str,
    pub step_seq: u32,
    /// The server run (an opaque id).
    pub run_id: &'a str,
    /// The change under work: the diff against the run's base.
    pub diff: Option<&'a str>,
    /// Tamma's own last test and lint output of the change.
    pub checks: Option<&'a str>,
    /// Live turn id shared between `WORKFLOW.INPUTS.RECORDED` and `COST.TURN.RECORDED`.
    pub live_turn_id: Option<&'a str>,
    /// Explicit earlier stage ids declared on the step directive (`StepDirective.reads_stages`).
    /// When non-empty, replaces the legacy `desktop-issue-cycle` role-based lookup.
    pub reads_stages: &'a [String],
    /// True when this step may change files, repositories, or external state (not read-only).
    /// Mutating steps stop closed if a `reads_stages` output is missing or truncated; read-only
    /// steps continue with an explicit note.
    pub mutating: bool,
}

fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    // Reserve space for `CUT_MARKER` so the stored string itself never exceeds `max` bytes and
    // `inputs::fenced(..., MAX_TEXT)` does not slice its leading bytes a second time.
    let mut end = max.saturating_sub(CUT_MARKER.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{CUT_MARKER}", &text[..end])
}

/// Formats read-only unavailable notes for every declared stage when no local workflow store is
/// attached to the executor.
pub fn format_unavailable_reads_stages(reads_stages: &[String]) -> String {
    let mut out = String::new();
    for req_stage in reads_stages {
        out.push_str(&format!(
            "\n\nOutput of earlier stage '{req_stage}':\nNOT AVAILABLE (this stage has not completed in this run)."
        ));
    }
    out
}

/// Drops superseded attempts (older entries for a `(run_id, stage_id)` that already has a newer
/// entry) first, then oldest unique entries if still over [`MAX_STEPS`]. Returns the evicted
/// `(run_id, stage_id)` pairs that no longer have any kept copy.
fn evict_excess(steps: &mut Vec<KeptStep>) -> Vec<(String, String)> {
    if steps.len() <= MAX_STEPS {
        return Vec::new();
    }
    // Pass 1: evict superseded attempts from oldest to newest while keeping the newest attempt
    // of every `(run_id, stage_id)` pair intact.
    let mut latest_idx: std::collections::BTreeMap<(String, String), usize> =
        std::collections::BTreeMap::new();
    for (idx, s) in steps.iter().enumerate() {
        latest_idx.insert((s.run_id.clone(), s.stage_id.clone()), idx);
    }
    let mut drop_count = steps.len() - MAX_STEPS;
    let mut kept_after_pass1 = Vec::with_capacity(steps.len());
    for (idx, s) in steps.drain(..).enumerate() {
        let is_latest = latest_idx
            .get(&(s.run_id.clone(), s.stage_id.clone()))
            .is_some_and(|&last| last == idx);
        if drop_count > 0 && !is_latest {
            drop_count -= 1;
            continue;
        }
        kept_after_pass1.push(s);
    }
    *steps = kept_after_pass1;

    // Pass 2: if still over `MAX_STEPS`, evict oldest surviving entries and record tombstones.
    let mut evicted = Vec::new();
    if steps.len() > MAX_STEPS {
        let extra = steps.len() - MAX_STEPS;
        for s in steps.drain(..extra) {
            if !s.run_id.is_empty() {
                evicted.push((s.run_id, s.stage_id));
            }
        }
    }
    evicted
}

/// The plan a planner step produced (its `clarify` step is a summary, not a plan).
/// The role an app-run step's result (Tamma's own checks) is kept under: never a model role, so
/// no step gets it in place of a model step's output (a test specification, a plan or a review);
/// only a step that names its stage in `reads_stages` reads it.
pub const APP_ROLE: &str = "app";

fn is_plan(s: &KeptStep) -> bool {
    s.role == "planner" && s.stage_id != "clarify"
}

impl Workflows {
    /// Keeps one step's output (the text the server only has a hash of) for later steps.
    pub fn keep_cloud_output(
        &self,
        wf: &WorkflowRow,
        run_id: &str,
        role: &str,
        stage_id: &str,
        step_seq: u32,
        text: &str,
    ) -> Result<()> {
        self.keep_step(wf, run_id, role, stage_id, step_seq, text, false)
    }

    /// [`Self::keep_cloud_output`]; `cut_before` says the text is already incomplete.
    #[allow(clippy::too_many_arguments)]
    fn keep_step(
        &self,
        wf: &WorkflowRow,
        run_id: &str,
        role: &str,
        stage_id: &str,
        step_seq: u32,
        text: &str,
        cut_before: bool,
    ) -> Result<()> {
        self.tx(|tx| {
            let mut steps: Vec<KeptStep> = inputs::kept(tx, SCOPE, &wf.workflow_id)?
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            steps.retain(|s| {
                !(s.run_id == run_id
                    && s.stage_id == stage_id
                    && s.step_seq == step_seq
                    && s.role == role)
            });
            let truncated = cut_before || text.len() > MAX_TEXT;
            let sha256 = crate::requirements::stages::sha256_hex(text.as_bytes());
            steps.push(KeptStep {
                run_id: run_id.to_owned(),
                role: role.to_owned(),
                stage_id: stage_id.to_owned(),
                step_seq,
                text: cut(text, MAX_TEXT),
                truncated,
                sha256,
            });
            let evicted = evict_excess(&mut steps);
            let mut tombstones: std::collections::BTreeMap<String, Vec<String>> =
                inputs::kept(tx, EVICTED_SCOPE, &wf.workflow_id)?
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
            let mut tombstones_changed = false;
            if !run_id.is_empty() {
                if let Some(list) = tombstones.get_mut(run_id) {
                    let before = list.len();
                    list.retain(|st| st != stage_id);
                    if list.len() != before {
                        tombstones_changed = true;
                    }
                    if list.is_empty() {
                        tombstones.remove(run_id);
                    }
                }
            }
            for (ev_run, ev_stage) in evicted {
                let list = tombstones.entry(ev_run).or_default();
                if !list.iter().any(|st| st == &ev_stage) {
                    list.push(ev_stage);
                    if list.len() > MAX_EVICTED_STAGES_PER_RUN {
                        let extra = list.len() - MAX_EVICTED_STAGES_PER_RUN;
                        list.drain(..extra);
                    }
                    tombstones_changed = true;
                }
            }
            while tombstones.len() > MAX_EVICTED_RUNS {
                if let Some(first_key) = tombstones.keys().next().cloned() {
                    tombstones.remove(&first_key);
                    tombstones_changed = true;
                }
            }
            if tombstones_changed {
                inputs::keep(
                    tx,
                    EVICTED_SCOPE,
                    &wf.workflow_id,
                    &serde_json::to_value(&tombstones)?,
                )?;
            }
            inputs::keep(tx, SCOPE, &wf.workflow_id, &serde_json::to_value(&steps)?)
        })
    }

    fn cloud_evicted(
        &self,
        workflow_id: &str,
    ) -> Result<std::collections::BTreeMap<String, Vec<String>>> {
        Ok(self
            .read(|c| inputs::kept(c, EVICTED_SCOPE, workflow_id))?
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default())
    }

    /// Records that every step of the child run `child_run_id` reads `stages` of its caller's
    /// run `parent_run_id` (`SubWorkflowSpawn.reads_stages`), next to the child's own
    /// `reads_stages`, and gets `item`, the target list entry a `for_each` child is for.
    /// The stages are checked like a step's own list; with neither, nothing is recorded.
    pub fn link_cloud_child(
        &self,
        wf: &WorkflowRow,
        parent_run_id: &str,
        child_run_id: &str,
        stages: &[String],
        item: Option<ChildItem>,
    ) -> Result<()> {
        // A caller's stage may share its id with the child's own stage: no stage is "current".
        validate_reads_stages("", stages)?;
        if stages.is_empty() && item.is_none() {
            return Ok(());
        }
        if parent_run_id.is_empty() || child_run_id.is_empty() || parent_run_id == child_run_id {
            return Err(crate::error::WorkflowError::coded(
                tamma_core::ErrorCode::InvalidParams,
                inputs::INVALID_READS_STAGES,
                "a child run reads the stages of another run that called it",
            ));
        }
        self.tx(|tx| {
            let mut links: Vec<ChildLink> = kept_list(tx, CHILD_READS_SCOPE, &wf.workflow_id)?;
            let link = ChildLink {
                child_run_id: child_run_id.to_owned(),
                parent_run_id: parent_run_id.to_owned(),
                stages: stages.to_vec(),
                item,
            };
            match links.iter().position(|l| l.child_run_id == child_run_id) {
                Some(at) => links[at] = link,
                None if links.len() >= MAX_CHILD_LINKS => {
                    return Err(crate::error::WorkflowError::coded(
                        tamma_core::ErrorCode::Conflict,
                        CHILD_LINKS_FULL,
                        format!(
                            "{MAX_CHILD_LINKS} child flows of this work run already read their caller's stages"
                        ),
                    ));
                }
                None => links.push(link),
            }
            inputs::keep(
                tx,
                CHILD_READS_SCOPE,
                &wf.workflow_id,
                &serde_json::to_value(&links)?,
            )
        })
    }

    /// The target list entry the child run `run_id` is for, when it is a `for_each` child.
    pub fn cloud_child_item(&self, workflow_id: &str, run_id: &str) -> Result<Option<ChildItem>> {
        Ok(self
            .cloud_child_link(workflow_id, run_id)?
            .and_then(|l| l.item))
    }

    /// The stages of its caller `run_id` reads, when it is a child run that names some.
    fn cloud_child_link(&self, workflow_id: &str, run_id: &str) -> Result<Option<ChildLink>> {
        let links: Vec<ChildLink> = self.read(|c| kept_list(c, CHILD_READS_SCOPE, workflow_id))?;
        Ok(links.into_iter().find(|l| l.child_run_id == run_id))
    }

    /// Drops the link of the child run `child_run_id` once its caller is done with it (it
    /// ended, or never started), so a work run that starts many children over its life never
    /// fills the table. A child with no link is left as it is.
    pub fn unlink_cloud_child(&self, workflow_id: &str, child_run_id: &str) -> Result<()> {
        self.tx(|tx| {
            let mut links: Vec<ChildLink> = kept_list(tx, CHILD_READS_SCOPE, workflow_id)?;
            let before = links.len();
            links.retain(|l| l.child_run_id != child_run_id);
            if links.len() == before {
                return Ok(());
            }
            inputs::keep(
                tx,
                CHILD_READS_SCOPE,
                workflow_id,
                &serde_json::to_value(&links)?,
            )
        })
    }

    /// Keeps the result of the caller's stage `stage_id` (step `step_seq`) in `parent_run_id`
    /// from the children it started, in spawn order (`(child run id, completed)`), so a later
    /// stage of the caller, or a later child, reads it under that stage id. It replaces what
    /// an earlier attempt of the stage kept.
    ///
    /// A child's result is its latest step output, never a person's local answer. One child
    /// without one leaves the stage missing. With several, each comes under its spawn number,
    /// and one that did not complete or saved nothing is named as missing and makes the whole
    /// result incomplete, as a cut output is, so a step that changes something stops on it.
    pub fn keep_cloud_child_result(
        &self,
        wf: &WorkflowRow,
        parent_run_id: &str,
        stage_id: &str,
        step_seq: u32,
        children: &[(&str, bool)],
    ) -> Result<()> {
        if children.is_empty() {
            return Err(no_children());
        }
        let results = self.child_results(&wf.workflow_id, children)?;
        let (text, cut_before) = match results.as_slice() {
            [Err(_)] => return self.forget_step(wf, parent_run_id, stage_id),
            [Ok(one)] => (one.text.clone(), one.is_truncated()),
            many => {
                let n = many.len();
                let text = many
                    .iter()
                    .enumerate()
                    .map(|(i, r)| {
                        let body = match r {
                            Ok(s) => s.text.as_str(),
                            Err(missing) => missing.as_str(),
                        };
                        format!("Result of child {} of {n}:\n{body}", i + 1)
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                let incomplete = many
                    .iter()
                    .any(|r| r.as_ref().map_or(true, |s| s.is_truncated()));
                (text, incomplete)
            }
        };
        self.forget_step(wf, parent_run_id, stage_id)?;
        self.keep_step(
            wf,
            parent_run_id,
            CHILD_RESULT_ROLE,
            stage_id,
            step_seq,
            &text,
            cut_before,
        )
    }

    /// Keeps the result of the caller's `for_each` stage `stage_id` (step `step_seq`) in
    /// `parent_run_id`, as [`Self::keep_cloud_child_result`] does, from the children of one
    /// answer, each with the target it is for (`(target number, child run id, completed)`,
    /// out of `total` targets). The children of the stage's earlier answers of the same attempt
    /// (`step_seq`) stay in it, by target; a child for a target it already holds replaces only
    /// that target's. A new attempt, or a list of another length, starts the result again.
    /// Each target comes under its number, even the only one; one with no child yet is named
    /// as missing and makes the result incomplete.
    pub fn keep_cloud_for_each_child_result(
        &self,
        wf: &WorkflowRow,
        parent_run_id: &str,
        stage_id: &str,
        step_seq: u32,
        total: usize,
        children: &[(usize, &str, bool)],
    ) -> Result<()> {
        if children.is_empty() {
            return Err(no_children());
        }
        let mut seen = std::collections::BTreeSet::new();
        if let Some((index, ..)) = children
            .iter()
            .find(|(i, ..)| *i >= total || !seen.insert(*i))
        {
            return Err(crate::error::WorkflowError::coded(
                tamma_core::ErrorCode::InvalidParams,
                inputs::INVALID_READS_STAGES,
                format!("target-{index} is not one target of the {total}, or comes twice"),
            ));
        }
        let pairs: Vec<(&str, bool)> = children.iter().map(|(_, c, done)| (*c, *done)).collect();
        let results = self.child_results(&wf.workflow_id, &pairs)?;
        let round = self.tx(|tx| {
            let mut all: Vec<ForEachResult> = kept_list(tx, CHILD_RESULTS_SCOPE, &wf.workflow_id)?;
            let at = all
                .iter()
                .position(|r| r.parent_run_id == parent_run_id && r.stage_id == stage_id);
            let mut round = match at.map(|i| all.remove(i)) {
                Some(r) if r.step_seq == step_seq && r.total == total => r,
                _ => ForEachResult {
                    parent_run_id: parent_run_id.to_owned(),
                    stage_id: stage_id.to_owned(),
                    step_seq,
                    total,
                    parts: Vec::new(),
                },
            };
            round
                .parts
                .retain(|p| !children.iter().any(|(i, ..)| p.index == *i));
            for ((index, ..), result) in children.iter().zip(&results) {
                // The joined result is cut at MAX_TEXT anyway: keep no more than that.
                let room = MAX_TEXT
                    .saturating_sub(round.parts.iter().map(|p| p.text.len()).sum::<usize>());
                let (text, missing, was_cut) = match result {
                    Ok(s) => (s.text.as_str(), false, s.is_truncated()),
                    Err(why) => (why.as_str(), true, false),
                };
                round.parts.push(TargetPart {
                    index: *index,
                    text: cut(text, room),
                    missing,
                    cut: was_cut || text.len() > room,
                });
            }
            round.parts.sort_by_key(|p| p.index);
            all.push(round.clone());
            let over = all.len().saturating_sub(MAX_FOR_EACH_RESULTS);
            all.drain(..over);
            inputs::keep(
                tx,
                CHILD_RESULTS_SCOPE,
                &wf.workflow_id,
                &serde_json::to_value(&all)?,
            )?;
            Ok(round)
        })?;
        let part = |i: usize| round.parts.iter().find(|p| p.index == i);
        let text = (0..total)
            .map(|i| {
                let body = part(i).map_or(
                    "NOT AVAILABLE (no child has run for this target yet).",
                    |p| p.text.as_str(),
                );
                format!("Result of child {} of {total} (target-{i}):\n{body}", i + 1)
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        let cut_before = (0..total).any(|i| part(i).is_none_or(|p| p.missing || p.cut));
        self.forget_step(wf, parent_run_id, stage_id)?;
        self.keep_step(
            wf,
            parent_run_id,
            CHILD_RESULT_ROLE,
            stage_id,
            step_seq,
            &text,
            cut_before,
        )
    }

    /// Each child's result, in order (`(child run id, completed)`): its latest step output,
    /// never a person's local answer, or why it has none.
    fn child_results(
        &self,
        workflow_id: &str,
        children: &[(&str, bool)],
    ) -> Result<Vec<std::result::Result<KeptStep, String>>> {
        let kept = self.cloud_outputs(workflow_id)?;
        let evicted = self.cloud_evicted(workflow_id)?;
        Ok(children
            .iter()
            .map(|(child, completed)| {
                if !completed {
                    return Err("NOT AVAILABLE (this child did not complete).".to_owned());
                }
                kept.iter()
                    .rev()
                    .find(|s| {
                        !s.run_id.is_empty() && s.run_id == *child && s.role != LOCAL_ANSWER_ROLE
                    })
                    .cloned()
                    .ok_or_else(|| {
                        if evicted.get(*child).is_some_and(|l| !l.is_empty()) {
                            format!("NOT AVAILABLE (this child's output was evicted after more than {MAX_STEPS} later steps completed in this work run).")
                        } else {
                            "NOT AVAILABLE (this child saved no output).".to_owned()
                        }
                    })
            })
            .collect())
    }

    /// Drops every kept output of `stage_id` in `run_id`: a new attempt replaces them.
    fn forget_step(&self, wf: &WorkflowRow, run_id: &str, stage_id: &str) -> Result<()> {
        self.tx(|tx| {
            let mut steps: Vec<KeptStep> = inputs::kept(tx, SCOPE, &wf.workflow_id)?
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let before = steps.len();
            steps.retain(|s| !(s.run_id == run_id && s.stage_id == stage_id));
            if steps.len() == before {
                return Ok(());
            }
            inputs::keep(tx, SCOPE, &wf.workflow_id, &serde_json::to_value(&steps)?)
        })
    }

    /// Pre-checks explicit `reads_stages` before any approval prompt, worktree creation, or
    /// non-provider call (`GitAction`, `FileIssue`, `sync`, triage writes). Records a blocked
    /// `WORKFLOW.INPUTS.RECORDED` event ONLY when stopping the step; returns `Ok(())` without
    /// emitting an event when the step may proceed.
    pub fn check_cloud_reads_stages(&self, wf: &WorkflowRow, step: &CloudStep<'_>) -> Result<()> {
        let link = self
            .cloud_child_link(&wf.workflow_id, step.run_id)?
            .filter(|l| !l.stages.is_empty());
        if step.reads_stages.is_empty() && link.is_none() {
            return Ok(());
        }
        let turn_id = format!(
            "{}:{}:{}:{}",
            step.run_id, step.stage_id, step.step_seq, step.role
        );
        if let Err(err) = validate_reads_stages(step.stage_id, step.reads_stages) {
            let mut set = InputSet::new(&wf.definition_id, step.stage_id, step.role)
                .with_brain_role(Some(step.role));
            set.mark_invalid_reads_stages();
            self.tx(|tx| {
                inputs::record(
                    tx,
                    inputs::TurnOf {
                        workflow_id: &wf.workflow_id,
                        project_id: &wf.project_id,
                        run_id: Some(step.run_id),
                        turn_id: &turn_id,
                        live_turn_id: step.live_turn_id,
                    },
                    &set,
                )
            })?;
            return Err(err);
        }
        if !step.mutating {
            return Ok(());
        }
        let kept = self.cloud_outputs(&wf.workflow_id)?;
        let mut set = InputSet::new(&wf.definition_id, step.stage_id, step.role)
            .with_brain_role(Some(step.role));
        let id_of = |s: &KeptStep| format!("tamma-ai:{}:{}:{}", s.role, s.stage_id, s.step_seq);
        for read in reads_of(step, &link) {
            match kept.iter().rev().find(|s| {
                s.stage_id == read.stage && !s.run_id.is_empty() && s.run_id == read.run_id
            }) {
                None => set.mark_missing_stage(&read.name()),
                Some(s) if s.text.trim().is_empty() => set.mark_missing_stage(&read.name()),
                Some(s) if s.is_truncated() => {
                    set.add(InputKind::StageResult, &id_of(s));
                    set.mark_truncated_stage(&read.name());
                }
                Some(s) => {
                    set.add(InputKind::StageResult, &id_of(s));
                }
            }
        }
        if !set.missing_stages().is_empty() || !set.truncated_stages().is_empty() {
            set.mark_blocked();
            self.tx(|tx| {
                inputs::record(
                    tx,
                    inputs::TurnOf {
                        workflow_id: &wf.workflow_id,
                        project_id: &wf.project_id,
                        run_id: Some(step.run_id),
                        turn_id: &turn_id,
                        live_turn_id: step.live_turn_id,
                    },
                    &set,
                )
            })?;
            return Err(reads_stages_block_error(step.stage_id, &set));
        }
        Ok(())
    }

    /// The step outputs kept for a work run, oldest first.
    pub fn cloud_outputs(&self, workflow_id: &str) -> Result<Vec<KeptStep>> {
        Ok(self
            .read(|c| inputs::kept(c, SCOPE, workflow_id))?
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default())
    }

    /// The most recent step output `run_id` saved on this computer, never a person's local
    /// answer, if any.
    pub fn latest_cloud_result_for_run(
        &self,
        workflow_id: &str,
        run_id: &str,
    ) -> Result<Option<KeptStep>> {
        Ok(self
            .cloud_outputs(workflow_id)?
            .into_iter()
            .rev()
            .find(|s| !run_id.is_empty() && s.run_id == run_id && s.role != LOCAL_ANSWER_ROLE))
    }

    /// Appends one successfully filed issue (`{number, url, reused, doc_location}`) to the
    /// run's result: `outputs.cloud_runs[run_id].filed_issues`, in the order filed.
    pub fn record_cloud_filed_issue(
        &self,
        wf: &WorkflowRow,
        run_id: &str,
        filed: serde_json::Value,
    ) -> Result<()> {
        let now = self.now();
        self.tx(|tx| {
            let mut outputs = crate::engine::load_workflow(tx, &wf.workflow_id)?.outputs;
            let runs = outputs
                .entry("cloud_runs".to_owned())
                .or_insert_with(|| serde_json::json!({}));
            if !runs.is_object() {
                *runs = serde_json::json!({});
            }
            let run = runs
                .as_object_mut()
                .expect("object")
                .entry(run_id.to_owned())
                .or_insert_with(|| serde_json::json!({}));
            if !run.is_object() {
                *run = serde_json::json!({});
            }
            let list = run
                .as_object_mut()
                .expect("object")
                .entry("filed_issues".to_owned())
                .or_insert_with(|| serde_json::json!([]));
            if !list.is_array() {
                *list = serde_json::json!([]);
            }
            // A step retried after its filing was saved files nothing new: the same issue (by
            // number, or by where it was written down when it has none) is listed once.
            let same = |e: &serde_json::Value| match filed["number"].as_u64().filter(|n| *n > 0) {
                Some(n) => e["number"].as_u64() == Some(n),
                None => {
                    e["number"].as_u64().unwrap_or(0) == 0
                        && e["doc_location"] == filed["doc_location"]
                        && e["url"] == filed["url"]
                }
            };
            let list = list.as_array_mut().expect("array");
            if !list.iter().any(same) {
                list.push(filed);
            }
            tx.execute(
                "UPDATE workflows SET outputs = ?2, updated_at = ?3 WHERE workflow_id = ?1",
                rusqlite::params![wf.workflow_id, serde_json::to_string(&outputs)?, now],
            )?;
            Ok(())
        })
    }

    /// Returns the latest completed local step output for `(run_id, stage_id)` on this workflow.
    /// Strictly scoped to `run_id` so outputs from an earlier run/continuation never match.
    pub fn cloud_step_output_by_stage(
        &self,
        workflow_id: &str,
        run_id: &str,
        stage_id: &str,
    ) -> Result<Option<KeptStep>> {
        if run_id.is_empty() || stage_id.is_empty() {
            return Ok(None);
        }
        let kept = self.cloud_outputs(workflow_id)?;
        Ok(kept
            .into_iter()
            .rev()
            .find(|s| s.run_id == run_id && s.stage_id == stage_id))
    }

    /// Resolves the local step output to show to the person (and hash-bind) for a human wait in
    /// `run_id`. Strictly scoped to `run_id` so a plan from an earlier run/continuation is never
    /// shown or bound.
    ///
    /// Resolution order:
    /// 1. Explicit `binds` -> exact stage matching `binds` in `run_id`, or if `binds == "plan"`,
    ///    the latest planner step (`is_plan`) in `run_id` (returns `None` if absent).
    /// 2. Fallback when `allow_latest_fallback` is true -> latest step in `run_id` matching
    ///    `wait_stage_id`, else latest `is_plan` step in `run_id`, else latest step in `run_id`.
    pub fn latest_cloud_step_for_wait(
        &self,
        workflow_id: &str,
        run_id: &str,
        binds: Option<&str>,
        wait_stage_id: &str,
        allow_latest_fallback: bool,
    ) -> Result<Option<KeptStep>> {
        if run_id.is_empty() {
            return Ok(None);
        }
        let kept: Vec<KeptStep> = self
            .cloud_outputs(workflow_id)?
            .into_iter()
            .filter(|s| s.run_id == run_id)
            .collect();
        if let Some(bind_key) = binds.filter(|s| !s.is_empty()) {
            if let Some(exact) = kept.iter().rev().find(|s| s.stage_id == bind_key) {
                return Ok(Some(exact.clone()));
            }
            if bind_key == "plan" {
                return Ok(kept.into_iter().rev().find(is_plan));
            }
            return Ok(None);
        }
        if !allow_latest_fallback {
            return Ok(None);
        }
        if !wait_stage_id.is_empty() {
            if let Some(same_stage) = kept.iter().rev().find(|s| s.stage_id == wait_stage_id) {
                return Ok(Some(same_stage.clone()));
            }
        }
        if let Some(plan) = kept.iter().rev().find(|s| is_plan(s)) {
            return Ok(Some(plan.clone()));
        }
        Ok(kept.into_iter().last())
    }

    /// The text every issue-cycle step this computer runs adds to the server's brief: the
    /// request, the person's answers and the approved requirements, then what the step's role
    /// needs from earlier steps, the change and Tamma's own checks. Fails closed when a needed
    /// input the run has would be left out; records the step's input set.
    pub fn cloud_turn_inputs(&self, wf: &WorkflowRow, step: &CloudStep<'_>) -> Result<String> {
        // A child that is only given its target list entry reads as any step does.
        let link = self
            .cloud_child_link(&wf.workflow_id, step.run_id)?
            .filter(|l| !l.stages.is_empty());
        let explicit_reads = !step.reads_stages.is_empty() || link.is_some();
        let turn_id = format!(
            "{}:{}:{}:{}",
            step.run_id, step.stage_id, step.step_seq, step.role
        );
        if !step.reads_stages.is_empty() {
            if let Err(err) = validate_reads_stages(step.stage_id, step.reads_stages) {
                let mut set = InputSet::new(&wf.definition_id, step.stage_id, step.role)
                    .with_brain_role(Some(step.role));
                set.mark_invalid_reads_stages();
                self.tx(|tx| {
                    inputs::record(
                        tx,
                        inputs::TurnOf {
                            workflow_id: &wf.workflow_id,
                            project_id: &wf.project_id,
                            run_id: Some(step.run_id),
                            turn_id: &turn_id,
                            live_turn_id: step.live_turn_id,
                        },
                        &set,
                    )
                })?;
                return Err(err);
            }
        }
        let asked = self.request_inputs(wf)?;
        let kept = self.cloud_outputs(&wf.workflow_id)?;
        let evicted = if explicit_reads {
            self.cloud_evicted(&wf.workflow_id)?
        } else {
            std::collections::BTreeMap::new()
        };
        let mut set = if explicit_reads {
            InputSet::new(&wf.definition_id, step.stage_id, step.role)
                .with_brain_role(Some(step.role))
        } else {
            InputSet::new(DEFINITION, step.stage_id, step.role)
                .with_policy_stage(step.role)
                .with_brain_role(Some(step.role))
        };
        let mut available = std::collections::BTreeSet::new();
        let mut out = String::new();
        let section = |out: &mut String, title: &str, body: &str| {
            out.push_str(&format!("\n\n{title}\n{body}"));
        };
        // What was asked, whether or not the requirements were settled first.
        if !asked.request.is_empty() {
            available.insert(InputKind::Request);
            set.add(InputKind::Request, "request");
            section(&mut out, "The request:", &asked.request.join("\n"));
        }
        for (kind, id) in &asked.manifest {
            if *kind == InputKind::Answers {
                available.insert(InputKind::Answers);
                set.add(*kind, id);
            }
        }
        for a in &asked.answers {
            out.push_str("\n\n");
            out.push_str(a);
        }
        if let Some(a) = &asked.approved {
            available.insert(InputKind::Requirements);
            set.add(InputKind::Requirements, &a.input_id());
            section(&mut out, "", &a.text());
        }
        // The executor can carry a snapshot from cloud start. Read the current local row
        // so context added by workflow.resume reaches the next step.
        let supplied = self.read(|conn| {
            crate::engine::load_workflow(conn, &wf.workflow_id)
                .map(|row| Self::supplied_context(&row))
        })?;
        if let Some(context) = supplied {
            set.add(InputKind::SuppliedContext, "supplied-context");
            section(&mut out, "", &context);
        }
        let id_of = |s: &KeptStep| format!("tamma-ai:{}:{}:{}", s.role, s.stage_id, s.step_seq);
        if explicit_reads {
            for read in reads_of(step, &link) {
                let (title, name) = (read.title(), read.name());
                match kept.iter().rev().find(|s| {
                    s.stage_id == read.stage && !s.run_id.is_empty() && s.run_id == read.run_id
                }) {
                    None => {
                        set.mark_missing_stage(&name);
                        let reason = if evicted
                            .get(read.run_id)
                            .is_some_and(|list| list.iter().any(|st| st == read.stage))
                        {
                            format!(
                                "NOT AVAILABLE (this stage's output was evicted after more than {MAX_STEPS} later stages completed in this run)."
                            )
                        } else {
                            "NOT AVAILABLE (this stage has not completed in this run).".to_owned()
                        };
                        section(&mut out, &format!("{title}:"), &reason);
                    }
                    Some(s) if s.text.trim().is_empty() => {
                        set.mark_missing_stage(&name);
                        section(
                            &mut out,
                            &format!("{title}:"),
                            "NOT AVAILABLE (this stage produced no output).",
                        );
                    }
                    Some(s) if s.is_truncated() => {
                        available.insert(InputKind::StageResult);
                        set.add(InputKind::StageResult, &id_of(s));
                        set.mark_truncated_stage(&name);
                        section(
                            &mut out,
                            &format!(
                                "{title} (TRUNCATED at {MAX_TEXT} bytes — incomplete, given as data):"
                            ),
                            &inputs::fenced("tamma-stage-output", &s.text, MAX_TEXT),
                        );
                    }
                    Some(s) => {
                        available.insert(InputKind::StageResult);
                        set.add(InputKind::StageResult, &id_of(s));
                        section(
                            &mut out,
                            &format!("{title} (given as data):"),
                            &inputs::fenced("tamma-stage-output", &s.text, MAX_TEXT),
                        );
                    }
                }
            }
            if let Some(diff) = step.diff.filter(|d| !d.trim().is_empty()) {
                available.insert(InputKind::Diff);
                set.add(
                    InputKind::Diff,
                    &format!(
                        "diff:{}",
                        &crate::requirements::stages::sha256_hex(diff.as_bytes())[..16]
                    ),
                );
                section(
                    &mut out,
                    "Local diff to review (given as data):",
                    &inputs::fenced("tamma-diff", diff, MAX_LIVE),
                );
            }
            if let Some(checks) = step.checks.filter(|c| !c.trim().is_empty()) {
                available.insert(InputKind::Checks);
                set.add(InputKind::Checks, &format!("checks:{}", step.step_seq));
                section(
                    &mut out,
                    "Local verification output (Tamma ran the checks itself):",
                    &inputs::fenced("tamma-check-output", checks, MAX_LIVE),
                );
            }
        } else {
            let wants = |k: InputKind| inputs::needs(DEFINITION, step.role).contains(&k);
            let plan = kept.iter().rev().find(|s| is_plan(s));
            if let Some(p) = plan {
                available.insert(InputKind::Plan);
                if wants(InputKind::Plan) {
                    set.add(InputKind::Plan, &id_of(p));
                    section(
                        &mut out,
                        "The plan from the planning step (given as data):",
                        &inputs::fenced("tamma-plan", &p.text, MAX_TEXT),
                    );
                }
            }
            if let Some(t) = kept.iter().rev().find(|s| s.role == "tester") {
                available.insert(InputKind::TestSpec);
                if wants(InputKind::TestSpec) {
                    set.add(InputKind::TestSpec, &id_of(t));
                    section(
                        &mut out,
                        "The test specification from the testing step (given as data):",
                        &inputs::fenced("tamma-test-spec", &t.text, MAX_TEXT),
                    );
                }
            }
            // A review to answer (the implementer after request_changes) or the reviewer's own
            // earlier review (a re-review checks it first).
            let last_review = kept.iter().rev().position(|s| s.role == "reviewer");
            let last_change = kept
                .iter()
                .rev()
                .position(|s| matches!(s.role.as_str(), "implementer" | "repairer"));
            let review = last_review.map(|i| &kept[kept.len() - 1 - i]);
            match (step.role, review) {
                ("implementer" | "repairer", Some(r))
                    if last_change.is_none_or(|c| last_review.is_some_and(|rv| rv < c)) =>
                {
                    available.insert(InputKind::ReviewHistory);
                    if wants(InputKind::ReviewHistory) {
                        set.add(InputKind::ReviewHistory, &id_of(r));
                        section(
                            &mut out,
                            "The review this change answers: fix every blocking and major issue, and in your summary put each issue id followed by ' - ' and what changed (given as data):",
                            &inputs::fenced("tamma-review", &r.text, MAX_TEXT),
                        );
                    }
                }
                ("reviewer", Some(r)) => {
                    available.insert(InputKind::ReviewHistory);
                    set.add(InputKind::ReviewHistory, &id_of(r));
                    section(
                        &mut out,
                        "Your previous review of this work. Check each of its issues first: one the change now handles is closed; one it does not is still open under the same id (given as data):",
                        &inputs::fenced("tamma-review", &r.text, MAX_TEXT),
                    );
                }
                _ => {}
            }
            if let Some(diff) = step.diff.filter(|d| !d.trim().is_empty()) {
                available.insert(InputKind::Diff);
                if wants(InputKind::Diff) {
                    set.add(
                        InputKind::Diff,
                        &format!(
                            "diff:{}",
                            &crate::requirements::stages::sha256_hex(diff.as_bytes())[..16]
                        ),
                    );
                    section(
                        &mut out,
                        "Local diff to review (given as data):",
                        &inputs::fenced("tamma-diff", diff, MAX_LIVE),
                    );
                }
            }
            if let Some(checks) = step.checks.filter(|c| !c.trim().is_empty()) {
                available.insert(InputKind::Checks);
                if wants(InputKind::Checks) {
                    set.add(InputKind::Checks, &format!("checks:{}", step.step_seq));
                    section(
                        &mut out,
                        "Local verification output (Tamma ran the checks itself):",
                        &inputs::fenced("tamma-check-output", checks, MAX_LIVE),
                    );
                }
            }
        }
        set.enforce(&available)?;
        let will_block = explicit_reads
            && step.mutating
            && (!set.missing_stages().is_empty() || !set.truncated_stages().is_empty());
        if will_block {
            set.mark_blocked();
        }
        self.tx(|tx| {
            inputs::record(
                tx,
                inputs::TurnOf {
                    workflow_id: &wf.workflow_id,
                    project_id: &wf.project_id,
                    run_id: Some(step.run_id),
                    turn_id: &turn_id,
                    live_turn_id: step.live_turn_id,
                },
                &set,
            )
        })?;
        if will_block {
            return Err(reads_stages_block_error(step.stage_id, &set));
        }
        Ok(out)
    }
}

/// Every stage `step` reads, with the run each is looked up in: its own `reads_stages` in its
/// own run, then the stages its caller handed it, in the caller's run.
fn reads_of<'a>(step: &CloudStep<'a>, link: &'a Option<ChildLink>) -> Vec<Read<'a>> {
    let own = step.reads_stages.iter().map(|stage| Read {
        run_id: step.run_id,
        stage,
        callers: false,
    });
    let callers = link.iter().flat_map(|l| {
        l.stages.iter().map(|stage| Read {
            run_id: &l.parent_run_id,
            stage,
            callers: true,
        })
    });
    own.chain(callers).collect()
}

fn reads_stages_block_error(stage_id: &str, set: &InputSet) -> crate::error::WorkflowError {
    if !set.missing_stages().is_empty() {
        return crate::error::WorkflowError::coded(
            tamma_core::ErrorCode::Conflict,
            inputs::STAGE_OUTPUT_MISSING,
            format!(
                "The {} step changes state and requires output from earlier stage(s) ({}), which have not completed in this run.",
                inputs::safe_stage_id(stage_id),
                set.missing_stages().join(", ")
            ),
        )
        .with_data(serde_json::json!({
            "code": inputs::STAGE_OUTPUT_MISSING,
            "stage": inputs::safe_stage_id(stage_id),
            "missing_stages": set.missing_stages(),
        }));
    }
    crate::error::WorkflowError::coded(
        tamma_core::ErrorCode::Conflict,
        inputs::STAGE_OUTPUT_TRUNCATED,
        format!(
            "The {} step changes state and requires output from earlier stage(s) ({}), whose stored output was truncated at {} bytes.",
            inputs::safe_stage_id(stage_id),
            set.truncated_stages().join(", "),
            MAX_TEXT
        ),
    )
    .with_data(serde_json::json!({
        "code": inputs::STAGE_OUTPUT_TRUNCATED,
        "stage": inputs::safe_stage_id(stage_id),
        "truncated_stages": set.truncated_stages(),
    }))
}

pub fn validate_reads_stages(current_stage: &str, reads_stages: &[String]) -> Result<()> {
    if reads_stages.len() > MAX_READS_STAGES {
        return Err(crate::error::WorkflowError::coded(
            tamma_core::ErrorCode::InvalidParams,
            inputs::INVALID_READS_STAGES,
            format!("reads_stages lists more than {MAX_READS_STAGES} stages"),
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for stage in reads_stages {
        let valid_chars = !stage.is_empty()
            && stage.len() <= 128
            && stage
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'));
        if !valid_chars || stage == current_stage || !seen.insert(stage.as_str()) {
            return Err(crate::error::WorkflowError::coded(
                tamma_core::ErrorCode::InvalidParams,
                inputs::INVALID_READS_STAGES,
                "reads_stages must contain unique valid earlier stage ids (never the current stage)",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod plan_binding_tests {
    use super::*;
    use crate::{Workflows, WorkflowsConfig};
    use std::sync::Arc;

    fn test_workflows() -> (tempfile::TempDir, Workflows, WorkflowRow) {
        let dir = tempfile::tempdir().unwrap();
        let w = Workflows::open(
            WorkflowsConfig::new(
                dir.path().into(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
            Arc::new(|_| Ok(())),
        )
        .unwrap();
        let wf = WorkflowRow {
            workflow_id: "wf-plan-test".into(),
            definition_id: DEFINITION.into(),
            definition_version: 1,
            issue_id: "#1".into(),
            project_id: "proj-1".into(),
            correlation_id: "corr-1".into(),
            status: "running".into(),
            stage_index: 0,
            generation: 1,
            dry_run: false,
            params: serde_json::json!({}),
            graph: Vec::new(),
            accepted: std::collections::BTreeMap::new(),
            outputs: serde_json::Map::new(),
            escalation: None,
            occurrence_id: None,
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
        };
        (dir, w, wf)
    }

    #[test]
    fn keep_cloud_output_records_exact_untruncated_sha256_and_scopes_lookup_by_run_id() {
        let (_dir, w, wf) = test_workflows();
        let plan_r1 = "Plan for run 1\n".repeat(400);
        let plan_r2 = "Plan for run 2\n".repeat(400);
        w.keep_cloud_output(&wf, "run-1", "planner", "plan", 1, &plan_r1)
            .unwrap();
        w.keep_cloud_output(&wf, "run-2", "planner", "plan", 1, &plan_r2)
            .unwrap();

        let step_r1 = w
            .cloud_step_output_by_stage(&wf.workflow_id, "run-1", "plan")
            .unwrap()
            .expect("run-1 plan");
        assert!(!step_r1.is_truncated());
        assert_eq!(
            step_r1.effective_sha256(),
            crate::requirements::stages::sha256_hex(plan_r1.as_bytes())
        );

        // Run-id isolation: run-3 never sees run-1 or run-2 plans.
        assert!(w
            .latest_cloud_step_for_wait(&wf.workflow_id, "run-3", Some("plan"), "plan", true)
            .unwrap()
            .is_none());

        // An explicit bind fails closed when absent (never falls back).
        assert!(w
            .latest_cloud_step_for_wait(
                &wf.workflow_id,
                "run-1",
                Some("missing_bind"),
                "plan",
                true
            )
            .unwrap()
            .is_none());

        // Oversized output records truncated=true and hashes the FULL original text.
        let huge = "X".repeat(MAX_TEXT + 512);
        w.keep_cloud_output(&wf, "run-1", "planner", "huge_plan", 2, &huge)
            .unwrap();
        let step_huge = w
            .cloud_step_output_by_stage(&wf.workflow_id, "run-1", "huge_plan")
            .unwrap()
            .expect("huge_plan");
        assert!(step_huge.is_truncated());
        assert_eq!(
            step_huge.effective_sha256(),
            crate::requirements::stages::sha256_hex(huge.as_bytes())
        );

        // Legacy row carrying CUT_MARKER without truncated=true is still flagged truncated.
        let legacy = KeptStep {
            run_id: "run-1".into(),
            role: "planner".into(),
            stage_id: "legacy".into(),
            step_seq: 1,
            text: format!("cut body{CUT_MARKER}"),
            truncated: false,
            sha256: String::new(),
        };
        assert!(legacy.is_truncated());
        assert_eq!(
            legacy.effective_sha256(),
            crate::requirements::stages::sha256_hex(legacy.text.as_bytes())
        );
        assert!(legacy.verified_untruncated_sha256().is_none());

        // Untruncated row whose text was altered without updating `sha256` fails closed.
        let mut tampered = step_r1.clone();
        tampered.text.push_str("\nTAMPERED");
        assert!(tampered.verified_untruncated_sha256().is_none());
        assert_eq!(
            step_r1.verified_untruncated_sha256().as_deref(),
            Some(step_r1.sha256.as_str())
        );
    }

    /// [`test_workflows`] with its row in the store, as a step's inputs read it fresh.
    fn stored_workflows() -> (tempfile::TempDir, Workflows, WorkflowRow) {
        let (dir, w, wf) = test_workflows();
        w.tx(|tx| {
            tx.execute(
                "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
                    project_id, correlation_id, status, stage_index, generation, dry_run, params,
                    graph, accepted, outputs, created_at, updated_at)
                 VALUES (?1, ?2, 1, '#1', 'proj-1', 'corr-1', 'running', 0, 1, 0, '{}',
                    '[]', '{}', '{}', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
                rusqlite::params![wf.workflow_id, wf.definition_id],
            )?;
            Ok(())
        })
        .unwrap();
        (dir, w, wf)
    }

    fn child_step<'a>(run_id: &'a str, stage_id: &'a str, mutating: bool) -> CloudStep<'a> {
        CloudStep {
            role: "researcher",
            stage_id,
            step_seq: 1,
            run_id,
            diff: None,
            checks: None,
            live_turn_id: None,
            reads_stages: &[],
            mutating,
        }
    }

    #[test]
    fn link_cloud_child_refuses_bad_lists_and_a_full_table() {
        let (_dir, w, wf) = test_workflows();
        let code = |r: Result<()>| r.unwrap_err().stable_code().map(str::to_owned);
        let bad = code(w.link_cloud_child(&wf, "p", "c", &["no spaces".into()], None));
        assert_eq!(bad.as_deref(), Some(inputs::INVALID_READS_STAGES));
        let own = code(w.link_cloud_child(&wf, "p", "p", &["a".into()], None));
        assert_eq!(own.as_deref(), Some(inputs::INVALID_READS_STAGES));
        let unnamed = code(w.link_cloud_child(&wf, "", "c", &["a".into()], None));
        assert_eq!(unnamed.as_deref(), Some(inputs::INVALID_READS_STAGES));

        // Nothing to read records nothing: the child keeps its own lookup.
        w.link_cloud_child(&wf, "p", "c", &[], None).unwrap();
        assert!(w.cloud_child_link(&wf.workflow_id, "c").unwrap().is_none());

        // A child linked again reads the newer list, in the same entry.
        w.link_cloud_child(&wf, "p", "c-0", &["a".into()], None)
            .unwrap();
        w.link_cloud_child(&wf, "p", "c-0", &["b".into()], None)
            .unwrap();
        let link = w.cloud_child_link(&wf.workflow_id, "c-0").unwrap().unwrap();
        assert_eq!(link.stages, ["b"]);
        for i in 1..MAX_CHILD_LINKS {
            w.link_cloud_child(&wf, "p", &format!("c-{i}"), &["a".into()], None)
                .unwrap();
        }
        // A full table drops no link (a dropped one would let its child run without the
        // caller's stages): the next child is refused, so it never starts.
        let full = code(w.link_cloud_child(&wf, "p", "c-new", &["a".into()], None));
        assert_eq!(full.as_deref(), Some(CHILD_LINKS_FULL));
        assert!(w
            .cloud_child_link(&wf.workflow_id, "c-0")
            .unwrap()
            .is_some());
        assert!(w
            .cloud_child_link(&wf.workflow_id, "c-new")
            .unwrap()
            .is_none());
        // A child already linked may still be linked again.
        w.link_cloud_child(&wf, "p", "c-0", &["a".into()], None)
            .unwrap();
    }

    #[test]
    fn a_work_run_starts_more_children_over_its_life_than_the_table_holds() {
        let (_dir, w, wf) = test_workflows();
        // A child still running keeps its link while the others come and go.
        w.link_cloud_child(&wf, "p", "c-running", &["a".into()], None)
            .unwrap();
        for i in 0..MAX_CHILD_LINKS * 2 {
            let child = format!("c-{i}");
            w.link_cloud_child(&wf, "p", &child, &["a".into()], None)
                .unwrap();
            w.unlink_cloud_child(&wf.workflow_id, &child).unwrap();
            assert!(w
                .cloud_child_link(&wf.workflow_id, &child)
                .unwrap()
                .is_none());
        }
        let running = w.cloud_child_link(&wf.workflow_id, "c-running").unwrap();
        assert_eq!(running.unwrap().stages, ["a"]);
        // A child with no link is left as it is.
        w.unlink_cloud_child(&wf.workflow_id, "c-never").unwrap();
        assert!(w
            .cloud_child_link(&wf.workflow_id, "c-running")
            .unwrap()
            .is_some());
    }

    #[test]
    fn unreadable_child_flow_state_stops_the_step_and_is_never_written_over() {
        let (_dir, w, wf) = stored_workflows();
        for scope in [CHILD_READS_SCOPE, CHILD_RESULTS_SCOPE] {
            w.tx(|tx| {
                inputs::keep(
                    tx,
                    scope,
                    &wf.workflow_id,
                    &serde_json::json!({"not": "a list"}),
                )
            })
            .unwrap();
        }
        let code = |r: Result<()>| r.unwrap_err().stable_code().map(str::to_owned);
        let unreadable = Some(CHILD_STATE_UNREADABLE.to_owned());
        assert_eq!(
            code(w.link_cloud_child(&wf, "p", "c", &["a".into()], None)),
            unreadable
        );
        assert_eq!(code(w.unlink_cloud_child(&wf.workflow_id, "c")), unreadable);
        assert_eq!(
            w.cloud_child_item(&wf.workflow_id, "c")
                .unwrap_err()
                .stable_code(),
            Some(CHILD_STATE_UNREADABLE)
        );
        assert_eq!(
            w.cloud_turn_inputs(&wf, &child_step("c", "look", false))
                .unwrap_err()
                .stable_code(),
            Some(CHILD_STATE_UNREADABLE)
        );
        w.keep_cloud_output(&wf, "c0", "researcher", "sum", 1, "zero")
            .unwrap();
        assert_eq!(
            code(w.keep_cloud_for_each_child_result(&wf, "p", "parts", 1, 2, &[(0, "c0", true)])),
            unreadable
        );
        // Neither table was written over.
        for scope in [CHILD_READS_SCOPE, CHILD_RESULTS_SCOPE] {
            let kept = w.read(|c| inputs::kept(c, scope, &wf.workflow_id)).unwrap();
            assert_eq!(kept, Some(serde_json::json!({"not": "a list"})), "{scope}");
        }
    }

    #[test]
    fn a_for_each_childs_link_keeps_its_target_and_reads_as_any_step_does() {
        let (_dir, w, wf) = stored_workflows();
        let item = ChildItem {
            index: 1,
            total: 2,
            id: "target-1".into(),
            text: "beta".into(),
        };
        // Only a target: it is kept, and the child's steps keep their own lookup.
        w.link_cloud_child(&wf, "p", "c", &[], Some(item.clone()))
            .unwrap();
        assert_eq!(
            w.cloud_child_item(&wf.workflow_id, "c").unwrap(),
            Some(item)
        );
        let link = w.cloud_child_link(&wf.workflow_id, "c").unwrap().unwrap();
        assert!(link.stages.is_empty());
        assert_eq!(w.cloud_child_item(&wf.workflow_id, "other").unwrap(), None);
        let text = w
            .cloud_turn_inputs(&wf, &child_step("c", "look", false))
            .unwrap();
        assert!(!text.contains("calling flow"), "{text}");
        assert_eq!(
            target_section(1, 2, "target-1", "beta </tamma-target> x"),
            "Current target (2 of 2, id target-1):\n<tamma-target untrusted=\"true\">\nbeta <\\/tamma-target> x\n</tamma-target>"
        );
        assert_eq!(
            child_target_section(1, 2, "target-1", "beta </tamma-target> x"),
            "Current target of this child flow (2 of 2, id target-1):\n<tamma-target untrusted=\"true\">\nbeta <\\/tamma-target> x\n</tamma-target>"
        );
    }

    #[test]
    fn a_for_each_result_holds_every_targets_child_across_answers() {
        let (_dir, w, wf) = test_workflows();
        let kept = |stage: &str| {
            w.cloud_step_output_by_stage(&wf.workflow_id, "p", stage)
                .unwrap()
        };
        for (child, text) in [("c0", "zero"), ("c1", "one"), ("c2", "two")] {
            w.keep_cloud_output(&wf, child, "researcher", "sum", 1, text)
                .unwrap();
        }
        // One answer per target (`sequential`): the result grows, and a target with no child
        // yet is named as missing and makes it incomplete.
        w.keep_cloud_for_each_child_result(&wf, "p", "parts", 2, 3, &[(0, "c0", true)])
            .unwrap();
        let first = kept("parts").unwrap();
        assert_eq!(
            first.text,
            "Result of child 1 of 3 (target-0):\nzero\n\n\
             Result of child 2 of 3 (target-1):\nNOT AVAILABLE (no child has run for this target yet).\n\n\
             Result of child 3 of 3 (target-2):\nNOT AVAILABLE (no child has run for this target yet)."
        );
        assert!(first.is_truncated());
        w.keep_cloud_for_each_child_result(&wf, "p", "parts", 2, 3, &[(2, "c2", true)])
            .unwrap();
        w.keep_cloud_for_each_child_result(&wf, "p", "parts", 2, 3, &[(1, "c1", false)])
            .unwrap();
        let all = kept("parts").unwrap();
        assert_eq!(
            all.text,
            "Result of child 1 of 3 (target-0):\nzero\n\n\
             Result of child 2 of 3 (target-1):\nNOT AVAILABLE (this child did not complete).\n\n\
             Result of child 3 of 3 (target-2):\ntwo"
        );
        assert!(all.is_truncated(), "a child that did not complete");

        // The same attempt starts target-1's child again: only that target's result changes.
        w.keep_cloud_for_each_child_result(&wf, "p", "parts", 2, 3, &[(1, "c1", true)])
            .unwrap();
        let redone = kept("parts").unwrap();
        assert_eq!(
            redone.text,
            "Result of child 1 of 3 (target-0):\nzero\n\n\
             Result of child 2 of 3 (target-1):\none\n\n\
             Result of child 3 of 3 (target-2):\ntwo"
        );
        assert!(!redone.is_truncated());

        // A new attempt of the stage starts its result again, even over as many targets.
        w.keep_cloud_for_each_child_result(&wf, "p", "parts", 5, 3, &[(1, "c1", true)])
            .unwrap();
        let retried = kept("parts").unwrap();
        assert!(
            retried
                .text
                .starts_with("Result of child 1 of 3 (target-0):\nNOT AVAILABLE (no child has run"),
            "{}",
            retried.text
        );
        assert!(!retried.text.contains("zero") && !retried.text.contains("two"));
        assert!(retried.is_truncated());

        // A list of another length starts it again too: nothing stale stays.
        w.keep_cloud_for_each_child_result(
            &wf,
            "p",
            "parts",
            7,
            2,
            &[(0, "c2", true), (1, "c1", true)],
        )
        .unwrap();
        let again = kept("parts").unwrap();
        assert_eq!(
            again.text,
            "Result of child 1 of 2 (target-0):\ntwo\n\nResult of child 2 of 2 (target-1):\none"
        );
        assert!(!again.is_truncated());
        assert_eq!(again.step_seq, 7);

        // One target comes under its number too, and one that did not complete is named.
        w.keep_cloud_for_each_child_result(&wf, "p", "solo", 3, 1, &[(0, "c1", true)])
            .unwrap();
        let solo = kept("solo").unwrap();
        assert_eq!(solo.text, "Result of child 1 of 1 (target-0):\none");
        assert!(!solo.is_truncated());
        w.keep_cloud_for_each_child_result(&wf, "p", "solo", 4, 1, &[(0, "c1", false)])
            .unwrap();
        let solo = kept("solo").unwrap();
        assert_eq!(
            solo.text,
            "Result of child 1 of 1 (target-0):\nNOT AVAILABLE (this child did not complete)."
        );
        assert!(solo.is_truncated());

        // A result needs the children it is from, each for one of the targets.
        for (total, children) in [
            (2, &[][..]),
            (2, &[(2, "c0", true)][..]),
            (0, &[(0, "c0", true)][..]),
            (2, &[(1, "c0", true), (1, "c1", true)][..]),
        ] {
            let err = w
                .keep_cloud_for_each_child_result(&wf, "p", "bad", 1, total, children)
                .unwrap_err();
            assert_eq!(
                err.stable_code(),
                Some(inputs::INVALID_READS_STAGES),
                "{err:?}"
            );
        }
        let err = w
            .keep_cloud_child_result(&wf, "p", "bad", 1, &[])
            .unwrap_err();
        assert_eq!(
            err.stable_code(),
            Some(inputs::INVALID_READS_STAGES),
            "{err:?}"
        );
        assert!(kept("bad").is_none());

        // What the children left past MAX_TEXT is cut, and the result says so; no more than
        // that is kept while the stage runs.
        for child in ["big0", "big1"] {
            w.keep_cloud_output(
                &wf,
                child,
                "researcher",
                "sum",
                1,
                &"y".repeat(MAX_TEXT - 4),
            )
            .unwrap();
        }
        w.keep_cloud_for_each_child_result(&wf, "p", "huge", 1, 2, &[(0, "big0", true)])
            .unwrap();
        w.keep_cloud_for_each_child_result(&wf, "p", "huge", 1, 2, &[(1, "big1", true)])
            .unwrap();
        assert!(kept("huge").unwrap().is_truncated());
        let stored = w
            .read(|c| inputs::kept(c, CHILD_RESULTS_SCOPE, &wf.workflow_id))
            .unwrap()
            .unwrap()
            .to_string();
        assert!(stored.len() < MAX_TEXT + 4096, "{}", stored.len());

        // Only the newest stages are held while they run: the oldest one's earlier targets
        // are then missing, so its result is incomplete, never wrong.
        w.keep_cloud_for_each_child_result(&wf, "p", "s0", 1, 2, &[(0, "c0", true)])
            .unwrap();
        for i in 1..=MAX_FOR_EACH_RESULTS {
            w.keep_cloud_for_each_child_result(
                &wf,
                "p",
                &format!("s{i}"),
                1,
                2,
                &[(0, "c0", true)],
            )
            .unwrap();
        }
        w.keep_cloud_for_each_child_result(&wf, "p", "s0", 1, 2, &[(1, "c1", true)])
            .unwrap();
        let dropped = kept("s0").unwrap();
        assert!(
            dropped
                .text
                .starts_with("Result of child 1 of 2 (target-0):\nNOT AVAILABLE"),
            "{}",
            dropped.text
        );
        assert!(dropped.is_truncated());
    }

    #[test]
    fn keep_cloud_child_result_keeps_each_childs_final_output_under_the_callers_stage() {
        let (_dir, w, wf) = test_workflows();
        let kept = |stage: &str| {
            w.cloud_step_output_by_stage(&wf.workflow_id, "p", stage)
                .unwrap()
        };
        // No child saved anything: nothing is kept, and the stage stays missing.
        w.keep_cloud_child_result(&wf, "p", "understand", 2, &[("c1", true)])
            .unwrap();
        assert!(kept("understand").is_none());

        w.keep_cloud_output(&wf, "c1", "researcher", "look", 1, "first look")
            .unwrap();
        w.keep_cloud_output(&wf, "c1", "researcher", "sum", 2, "c1 final")
            .unwrap();
        // A person's local answer in the child is never its result.
        w.keep_cloud_output(&wf, "c1", "user", "confirm", 0, "PERSON'S ANSWER")
            .unwrap();
        w.keep_cloud_child_result(&wf, "p", "understand", 2, &[("c1", true)])
            .unwrap();
        let one = kept("understand").unwrap();
        assert_eq!(
            (one.text.as_str(), one.role.as_str()),
            ("c1 final", CHILD_RESULT_ROLE)
        );
        assert!(!one.is_truncated());

        // A later attempt of the stage whose child did not complete leaves no stale result.
        w.keep_cloud_child_result(&wf, "p", "understand", 5, &[("c1", false)])
            .unwrap();
        assert!(
            kept("understand").is_none(),
            "the earlier attempt's result is gone"
        );

        // Several children: each under its spawn number. A child that did not complete, or
        // saved nothing, is named as missing and makes the whole result incomplete.
        w.keep_cloud_output(&wf, "c3", "researcher", "sum", 1, "c3 final")
            .unwrap();
        w.keep_cloud_child_result(
            &wf,
            "p",
            "parts",
            3,
            &[("c1", true), ("c2", false), ("c3", true), ("c4", true)],
        )
        .unwrap();
        let parts = kept("parts").unwrap();
        assert_eq!(
            parts.text,
            "Result of child 1 of 4:\nc1 final\n\n\
             Result of child 2 of 4:\nNOT AVAILABLE (this child did not complete).\n\n\
             Result of child 3 of 4:\nc3 final\n\n\
             Result of child 4 of 4:\nNOT AVAILABLE (this child saved no output)."
        );
        assert!(
            parts.is_truncated(),
            "an incomplete result stops editing steps"
        );

        // All complete and whole: the joined result is whole.
        w.keep_cloud_child_result(&wf, "p", "parts", 4, &[("c1", true), ("c3", true)])
            .unwrap();
        let whole = kept("parts").unwrap();
        assert_eq!(
            whole.text,
            "Result of child 1 of 2:\nc1 final\n\nResult of child 2 of 2:\nc3 final"
        );
        assert!(!whole.is_truncated());

        // One cut output marks the whole cut.
        w.keep_cloud_output(
            &wf,
            "c2",
            "researcher",
            "sum",
            1,
            &"x".repeat(MAX_TEXT + 10),
        )
        .unwrap();
        w.keep_cloud_child_result(&wf, "p", "parts", 6, &[("c1", true), ("c2", true)])
            .unwrap();
        assert!(kept("parts").unwrap().is_truncated());
        w.keep_cloud_child_result(&wf, "p", "solo", 7, &[("c2", true)])
            .unwrap();
        assert!(kept("solo").unwrap().is_truncated());
    }

    #[test]
    fn a_childs_evicted_output_is_named_as_evicted() {
        let (_dir, w, wf) = test_workflows();
        w.keep_cloud_output(&wf, "c1", "researcher", "sum", 1, "c1 final")
            .unwrap();
        for i in 1..=MAX_STEPS {
            w.keep_cloud_output(&wf, "c2", "researcher", &format!("s{i}"), 1, "later")
                .unwrap();
        }
        w.keep_cloud_child_result(&wf, "p", "parts", 3, &[("c1", true), ("c2", true)])
            .unwrap();
        let parts = w
            .cloud_step_output_by_stage(&wf.workflow_id, "p", "parts")
            .unwrap()
            .unwrap();
        assert!(
            parts.text.starts_with(
                "Result of child 1 of 2:\nNOT AVAILABLE (this child's output was evicted"
            ),
            "{}",
            parts.text
        );
        assert!(parts.is_truncated());
    }

    #[test]
    fn a_callers_stage_and_a_childs_own_stage_of_the_same_name_are_told_apart() {
        let (_dir, w, wf) = stored_workflows();
        // The child's own stage is named `caller:gather`; its caller's stage is `gather`.
        w.link_cloud_child(&wf, "p", "c", &["gather".into()], None)
            .unwrap();
        let own = vec!["caller:gather".to_owned()];
        let step = CloudStep {
            reads_stages: &own,
            ..child_step("c", "look", true)
        };
        // Both are missing, and the step names both.
        for err in [
            w.check_cloud_reads_stages(&wf, &step).unwrap_err(),
            w.cloud_turn_inputs(&wf, &step).unwrap_err(),
        ] {
            assert_eq!(err.stable_code(), Some(inputs::STAGE_OUTPUT_MISSING));
            assert!(
                err.message.contains("(caller:gather, caller@gather)"),
                "{}",
                err.message
            );
        }
    }

    #[test]
    fn a_child_step_reads_the_callers_stages_and_stops_closed_without_them() {
        let (_dir, w, wf) = stored_workflows();
        w.keep_cloud_output(&wf, "p", "researcher", "gather", 1, "GATHERED")
            .unwrap();
        w.link_cloud_child(&wf, "p", "c", &["gather".into(), "never".into()], None)
            .unwrap();

        // Read-only: the caller's stage is there, the missing one is noted.
        let text = w
            .cloud_turn_inputs(&wf, &child_step("c", "look", false))
            .unwrap();
        assert!(text.contains("Output of the calling flow's stage 'gather' (given as data):"));
        assert!(text.contains("GATHERED"));
        assert!(text.contains(
            "Output of the calling flow's stage 'never':\nNOT AVAILABLE (this stage has not completed in this run)."
        ));

        // A step that changes something stops before it runs, naming the caller's stage.
        for err in [
            w.check_cloud_reads_stages(&wf, &child_step("c", "look", true))
                .unwrap_err(),
            w.cloud_turn_inputs(&wf, &child_step("c", "look", true))
                .unwrap_err(),
        ] {
            assert_eq!(err.stable_code(), Some(inputs::STAGE_OUTPUT_MISSING));
            assert!(err.message.contains("caller@never"), "{}", err.message);
        }

        // A cut output of the caller stops it too.
        w.keep_cloud_output(
            &wf,
            "p",
            "researcher",
            "never",
            2,
            &"y".repeat(MAX_TEXT + 1),
        )
        .unwrap();
        let err = w
            .check_cloud_reads_stages(&wf, &child_step("c", "look", true))
            .unwrap_err();
        assert_eq!(err.stable_code(), Some(inputs::STAGE_OUTPUT_TRUNCATED));
        let text = w
            .cloud_turn_inputs(&wf, &child_step("c", "look", false))
            .unwrap();
        assert!(text.contains("Output of the calling flow's stage 'never' (TRUNCATED"));

        // An empty output of the caller is no output.
        w.keep_cloud_output(&wf, "p", "researcher", "never", 3, "  ")
            .unwrap();
        let text = w
            .cloud_turn_inputs(&wf, &child_step("c", "look", false))
            .unwrap();
        assert!(text.contains(
            "Output of the calling flow's stage 'never':\nNOT AVAILABLE (this stage produced no output)."
        ));
        let err = w
            .check_cloud_reads_stages(&wf, &child_step("c", "look", true))
            .unwrap_err();
        assert_eq!(err.stable_code(), Some(inputs::STAGE_OUTPUT_MISSING));

        // A step that is not a linked child reads nothing of the caller.
        let text = w
            .cloud_turn_inputs(&wf, &child_step("other", "look", false))
            .unwrap();
        assert!(!text.contains("GATHERED"));
        w.check_cloud_reads_stages(&wf, &child_step("other", "look", true))
            .unwrap();
    }

    #[test]
    fn a_child_is_told_when_its_callers_stage_was_evicted() {
        let (_dir, w, wf) = stored_workflows();
        w.keep_cloud_output(&wf, "p", "researcher", "s0", 1, "old")
            .unwrap();
        for i in 1..=MAX_STEPS {
            w.keep_cloud_output(&wf, "p", "researcher", &format!("s{i}"), 1, "later")
                .unwrap();
        }
        w.link_cloud_child(&wf, "p", "c", &["s0".into()], None)
            .unwrap();
        let text = w
            .cloud_turn_inputs(&wf, &child_step("c", "look", false))
            .unwrap();
        assert!(
            text.contains("NOT AVAILABLE (this stage's output was evicted"),
            "{text}"
        );
    }
}
