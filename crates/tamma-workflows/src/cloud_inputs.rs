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
/// Engine 8 hash locks: which stage's saved output each hash name of a run is of.
const HASH_LOCKS_SCOPE: &str = "cloud.hash_locks";
/// The most hash locks kept per Brain run (its newest): another run's locks never evict them.
const MAX_HASH_LOCKS: usize = 64;
const CUT_MARKER: &str = "\n…[cut]";
/// The definition the issue-cycle steps are checked and recorded against.
pub const DEFINITION: &str = "desktop-issue-cycle";
/// The most step outputs kept per work run (the newest).
pub const MAX_STEPS: usize = 32;
/// The most of one step output kept.
pub const MAX_TEXT: usize = 64 * 1024;
/// The most stage ids a step may list in `reads_stages`.
pub const MAX_READS_STAGES: usize = 8;
/// The most of a check output one step gets. Review diffs use [`crate::inputs::MAX_REVIEW_DIFF`].
const MAX_LIVE: usize = 48 * 1024;
pub use crate::inputs::{
    format_bounded_diff, format_bounded_diff_with_omitted, format_partial_review_notice,
    BoundedDiff, MAX_REVIEW_DIFF,
};
/// Local-only scope for persisted partial-review block state, keyed by workflow or run id so
/// retry-without-change and `wait_note` survive restarts without leaving this computer.
const PARTIAL_REVIEW_SCOPE: &str = "partial_review";

/// Persisted local-only state for a blocked partial review, scoped to the exact wait so
/// unrelated `blocked` waits at other stages never display a stale partial-review notice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialReviewBlock {
    pub hash: String,
    pub note: String,
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub stage_id: String,
    #[serde(default)]
    pub step_seq: u32,
}
/// Cap on evicted run/stage tombstones kept per workflow row.
const MAX_EVICTED_RUNS: usize = 64;
const MAX_EVICTED_STAGES_PER_RUN: usize = 64;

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
    /// For `role == "user"` wait answers, the `wait_id` that produced this answer so retries of
    /// the same wait replace in place while distinct waits on the same stage each keep their own
    /// monotonic sequence number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_id: Option<String>,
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
    /// An engine 8 `match` step's locked output and the hash it was given. The turn reads that
    /// exact saved output for its stage, and only when it still hashes to `sha256`, in the same
    /// read that builds the turn's inputs.
    pub pinned: Option<PinnedOutput<'a>>,
}

/// One saved step output, by where it was kept: the stage and step whose turn saved it, and
/// the role the turn ran as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepRow {
    pub stage_id: String,
    pub step_seq: u32,
    pub role: String,
}

impl StepRow {
    fn is(&self, run_id: &str, s: &KeptStep) -> bool {
        s.run_id == run_id
            && s.stage_id == self.stage_id
            && s.step_seq == self.step_seq
            && s.role == self.role
    }
}

/// See [`CloudStep::pinned`].
#[derive(Debug, Clone, Copy)]
pub struct PinnedOutput<'a> {
    pub row: &'a StepRow,
    pub sha256: &'a str,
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

/// Drops superseded attempts (older entries for a run, stage and role that already has a newer
/// one) first, then the oldest entries if still over [`MAX_STEPS`]. An app call's output does not
/// supersede the model turn's of the same stage. An output a kept lock names stays, whatever its
/// age, and does not count: a `match` step or a gate still needs it, and a run with many locks
/// must not lose its other outputs for them. The newest, just saved, stays too. Returns the
/// evicted `(run_id, stage_id)` pairs that no longer have any kept copy.
fn evict_excess(steps: &mut Vec<KeptStep>, locks: &[HashLock]) -> Vec<(String, String)> {
    let unlocked: Vec<usize> = (0..steps.len())
        .filter(|&i| steps[i].role != "user" && !locks.iter().any(|l| l.names(&steps[i])))
        .collect();
    let extra = unlocked.len().saturating_sub(MAX_STEPS);
    if extra == 0 {
        return Vec::new();
    }
    let superseded = |i: usize| {
        let s = &steps[i];
        steps[i + 1..]
            .iter()
            .any(|l| l.run_id == s.run_id && l.stage_id == s.stage_id && l.role == s.role)
    };
    let last = steps.len() - 1;
    let (first, then): (Vec<usize>, Vec<usize>) = unlocked
        .into_iter()
        .filter(|&i| i != last)
        .partition(|&i| superseded(i));
    let drop: std::collections::BTreeSet<usize> =
        first.into_iter().chain(then).take(extra).collect();
    let mut evicted = Vec::new();
    let mut index = 0;
    steps.retain(|s| {
        let dropped = drop.contains(&index);
        index += 1;
        if dropped && !s.run_id.is_empty() {
            evicted.push((s.run_id.clone(), s.stage_id.clone()));
        }
        !dropped
    });
    evicted.retain(|(run, stage)| {
        !steps
            .iter()
            .any(|s| s.role != "user" && s.run_id == *run && s.stage_id == *stage)
    });
    evicted
}

/// One engine 8 hash lock: hash `name` in run `run_id` is of the output saved as `row`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct HashLock {
    run_id: String,
    name: String,
    #[serde(flatten)]
    row: StepRow,
    /// Set until the locking step ends: what this name was of before the step
    /// ([`Workflows::settle_hash_lock`]). Kept here, so a stop in between loses nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unsettled: Option<Before>,
}

/// The output a hash name was of before a step that has not ended yet locked it again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Before {
    row: Option<StepRow>,
}

impl HashLock {
    /// Whether the lock needs `s`: it is of it, or goes back to it when its step fails.
    fn names(&self, s: &KeptStep) -> bool {
        self.row.is(&self.run_id, s)
            || self
                .unsettled
                .as_ref()
                .and_then(|b| b.row.as_ref())
                .is_some_and(|r| r.is(&self.run_id, s))
    }
}

/// The hash locks kept for `workflow_id`. A list that does not read is logged (its scope and
/// what was wrong, never its content) and treated as empty: every lock in it is then missing,
/// so a `match` step fails closed (`hash_missing`).
fn hash_locks(conn: &rusqlite::Connection, workflow_id: &str) -> Result<Vec<HashLock>> {
    let Some(value) = inputs::kept(conn, HASH_LOCKS_SCOPE, workflow_id)? else {
        return Ok(Vec::new());
    };
    Ok(
        serde_json::from_value(value).unwrap_or_else(|e: serde_json::Error| {
            tracing::warn!(
                scope = HASH_LOCKS_SCOPE,
                error_kind = ?e.classify(),
                "could not read the kept hash locks; treating them as missing"
            );
            Vec::new()
        }),
    )
}

/// The pinned output of a `match` step's turn, from `kept` (one read), or why the turn must
/// not run: the output is not kept whole, or no longer hashes to what the step was given.
/// Every other output of the pinned stage in the run is dropped, so whatever the turn reads of
/// that stage is exactly the locked output.
fn pin(kept: Vec<KeptStep>, run_id: &str, pinned: &PinnedOutput<'_>) -> Result<Vec<KeptStep>> {
    let refused = |stable: &str, message: &str| {
        crate::error::WorkflowError::coded(tamma_core::ErrorCode::Conflict, stable, message)
    };
    let now = kept
        .iter()
        .find(|s| pinned.row.is(run_id, s))
        .and_then(KeptStep::verified_untruncated_sha256)
        .ok_or_else(|| {
            refused(
                inputs::LOCKED_OUTPUT_MISSING,
                "the locked output is not kept whole",
            )
        })?;
    if now != pinned.sha256 {
        return Err(refused(
            inputs::LOCKED_OUTPUT_CHANGED,
            "the locked output changed",
        ));
    }
    Ok(kept
        .into_iter()
        .filter(|s| {
            s.role == "user"
                || pinned.row.is(run_id, s)
                || !(s.run_id == run_id && s.stage_id == pinned.row.stage_id)
        })
        .collect())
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
    /// Atomically persists a person's wait answer for `(run_id, stage_id, wait_id)` inside a
    /// single SQLite transaction. Retrying the same `wait_id` replaces its text in place;
    /// distinct `wait_id`s on the same stage allocate monotonic `step_seq` values so identical
    /// text across distinct waits is preserved and concurrent writers cannot overwrite each other.
    pub fn keep_cloud_user_answer(
        &self,
        wf: &WorkflowRow,
        run_id: &str,
        stage_id: &str,
        wait_id: &str,
        text: &str,
    ) -> Result<()> {
        self.tx(|tx| {
            let mut steps: Vec<KeptStep> = inputs::kept(tx, SCOPE, &wf.workflow_id)?
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let existing_seq = steps
                .iter()
                .find(|s| {
                    s.role == "user" && s.run_id == run_id && s.wait_id.as_deref() == Some(wait_id)
                })
                .map(|s| s.step_seq);
            let step_seq = match existing_seq {
                Some(seq) => {
                    steps.retain(|s| {
                        !(s.role == "user"
                            && s.run_id == run_id
                            && s.wait_id.as_deref() == Some(wait_id))
                    });
                    seq
                }
                None => steps
                    .iter()
                    .filter(|s| s.role == "user" && s.run_id == run_id && s.stage_id == stage_id)
                    .map(|s| s.step_seq)
                    .max()
                    .unwrap_or(0)
                    .saturating_add(1),
            };
            let truncated = text.len() > MAX_TEXT;
            let sha256 = crate::requirements::stages::sha256_hex(text.as_bytes());
            steps.push(KeptStep {
                run_id: run_id.to_owned(),
                role: "user".to_owned(),
                stage_id: stage_id.to_owned(),
                step_seq,
                text: cut(text, MAX_TEXT),
                truncated,
                sha256,
                wait_id: Some(wait_id.to_owned()),
            });
            inputs::keep(tx, SCOPE, &wf.workflow_id, &serde_json::to_value(&steps)?)
        })
    }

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
            let truncated = text.len() > MAX_TEXT;
            let sha256 = crate::requirements::stages::sha256_hex(text.as_bytes());
            steps.push(KeptStep {
                run_id: run_id.to_owned(),
                role: role.to_owned(),
                stage_id: stage_id.to_owned(),
                step_seq,
                text: cut(text, MAX_TEXT),
                truncated,
                sha256,
                wait_id: None,
            });
            let evicted = evict_excess(&mut steps, &hash_locks(tx, &wf.workflow_id)?);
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

    /// Keeps, next to the run's saved outputs, that hash `name` in `run_id` is of the output
    /// saved as `row` (engine 8 `hash.lock`), so a `match` step or a gate's `binds` finds it
    /// after a restart. A later lock of the same name in the same run replaces the earlier one.
    /// Fails when that output is not kept. A lock whose output is no longer kept is dropped (it
    /// can match nothing).
    ///
    /// The step that locks still runs: [`Self::settle_hash_lock`] says how it ended. Until then
    /// the lock also keeps what it replaced. Tamma can stop before that; a step that then locks
    /// the name again still goes back to the output of the last step that succeeded.
    pub fn keep_hash_lock(
        &self,
        wf: &WorkflowRow,
        run_id: &str,
        name: &str,
        row: &StepRow,
    ) -> Result<()> {
        self.tx(|tx| {
            let steps: Vec<KeptStep> = inputs::kept(tx, SCOPE, &wf.workflow_id)?
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            if !steps.iter().any(|s| row.is(run_id, s)) {
                return Err(crate::error::WorkflowError::coded(
                    tamma_core::ErrorCode::Conflict,
                    inputs::LOCKED_OUTPUT_MISSING,
                    "the output to lock is not kept",
                ));
            }
            let mut locks = hash_locks(tx, &wf.workflow_id)?;
            locks.retain(|l| steps.iter().any(|s| l.names(s)));
            match locks
                .iter_mut()
                .find(|l| l.run_id == run_id && l.name == name)
            {
                Some(l) => {
                    let before = std::mem::replace(&mut l.row, row.clone());
                    l.unsettled.get_or_insert(Before { row: Some(before) });
                }
                None => locks.push(HashLock {
                    run_id: run_id.to_owned(),
                    name: name.to_owned(),
                    row: row.clone(),
                    unsettled: Some(Before { row: None }),
                }),
            }
            inputs::keep(
                tx,
                HASH_LOCKS_SCOPE,
                &wf.workflow_id,
                &serde_json::to_value(&locks)?,
            )
        })
    }

    /// The step that locked `name` ended. When it `succeeded` the lock stands, and the run keeps
    /// its own newest [`MAX_HASH_LOCKS`]. When not, the name is of what it was before the step,
    /// or of nothing: a failed step locks nothing.
    pub fn settle_hash_lock(
        &self,
        wf: &WorkflowRow,
        run_id: &str,
        name: &str,
        succeeded: bool,
    ) -> Result<()> {
        self.tx(|tx| {
            let mut locks = hash_locks(tx, &wf.workflow_id)?;
            let Some(at) = locks
                .iter()
                .position(|l| l.run_id == run_id && l.name == name)
            else {
                return Ok(());
            };
            let Some(before) = locks[at].unsettled.take() else {
                return Ok(());
            };
            if succeeded {
                let newest = locks.remove(at);
                locks.push(newest);
            } else if let Some(row) = before.row {
                locks[at].row = row;
            } else {
                locks.remove(at);
            }
            let in_run = locks.iter().filter(|l| l.run_id == run_id).count();
            if in_run > MAX_HASH_LOCKS {
                let mut extra = in_run - MAX_HASH_LOCKS;
                locks.retain(|l| {
                    let drop = extra > 0 && l.run_id == run_id;
                    extra -= usize::from(drop);
                    !drop
                });
            }
            inputs::keep(
                tx,
                HASH_LOCKS_SCOPE,
                &wf.workflow_id,
                &serde_json::to_value(&locks)?,
            )
        })
    }

    /// Run `run_id` ended: nothing matches its hashes any more, so its locks go and the outputs
    /// they kept count like any other.
    pub fn drop_hash_locks(&self, wf: &WorkflowRow, run_id: &str) -> Result<()> {
        self.tx(|tx| {
            let mut locks = hash_locks(tx, &wf.workflow_id)?;
            let before = locks.len();
            locks.retain(|l| l.run_id != run_id);
            if locks.len() == before {
                return Ok(());
            }
            inputs::keep(
                tx,
                HASH_LOCKS_SCOPE,
                &wf.workflow_id,
                &serde_json::to_value(&locks)?,
            )
        })
    }

    /// The saved output hash `name` in `run_id` is of ([`Self::keep_hash_lock`]).
    pub fn hash_lock(
        &self,
        workflow_id: &str,
        run_id: &str,
        name: &str,
    ) -> Result<Option<StepRow>> {
        Ok(self
            .read(|c| hash_locks(c, workflow_id))?
            .into_iter()
            .find(|l| l.run_id == run_id && l.name == name)
            .map(|l| l.row))
    }

    /// The output saved as `row` in `run_id`: exactly that one, not the newest of its stage.
    pub fn cloud_step_output_by_row(
        &self,
        workflow_id: &str,
        run_id: &str,
        row: &StepRow,
    ) -> Result<Option<KeptStep>> {
        Ok(self
            .cloud_outputs(workflow_id)?
            .into_iter()
            .find(|s| row.is(run_id, s)))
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

    /// Pre-checks explicit `reads_stages` before any approval prompt, worktree creation, or
    /// non-provider call (`GitAction`, `FileIssue`, `sync`, triage writes). Records a blocked
    /// `WORKFLOW.INPUTS.RECORDED` event ONLY when stopping the step; returns `Ok(())` without
    /// emitting an event when the step may proceed.
    pub fn check_cloud_reads_stages(&self, wf: &WorkflowRow, step: &CloudStep<'_>) -> Result<()> {
        if step.reads_stages.is_empty() {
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
        for req_stage in step.reads_stages {
            match kept.iter().rev().find(|s| {
                s.role != "user"
                    && s.stage_id == *req_stage
                    && !s.run_id.is_empty()
                    && s.run_id == step.run_id
            }) {
                None => set.mark_missing_stage(req_stage),
                Some(s) if s.text.trim().is_empty() => set.mark_missing_stage(req_stage),
                Some(s) if s.is_truncated() => {
                    set.add(InputKind::StageResult, &id_of(s));
                    set.mark_truncated_stage(req_stage);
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

    /// Returns the most recently saved local step output for `run_id`, if any.
    pub fn latest_cloud_output_for_run(
        &self,
        workflow_id: &str,
        run_id: &str,
    ) -> Result<Option<KeptStep>> {
        Ok(self
            .cloud_outputs(workflow_id)?
            .into_iter()
            .rev()
            .find(|s| !run_id.is_empty() && s.run_id == run_id && s.role != "user"))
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
            .find(|s| s.run_id == run_id && s.stage_id == stage_id && s.role != "user"))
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
            .filter(|s| s.run_id == run_id && s.role != "user")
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
    /// Persists the full diff SHA-256, local human notice, and exact wait scope for a blocked
    /// partial review so retrying an unchanged diff starts no new AI turn and `wait_note`
    /// survives restarts while matching only that wait. Never leaves this computer.
    pub fn record_partial_review_block(
        &self,
        workflow_id: &str,
        block: &PartialReviewBlock,
    ) -> Result<()> {
        let val = serde_json::to_value(block)?;
        self.tx(|tx| inputs::keep(tx, PARTIAL_REVIEW_SCOPE, workflow_id, &val))
    }

    /// Loads the persisted [`PartialReviewBlock`] for `workflow_id`, if any.
    pub fn load_partial_review_block(
        &self,
        workflow_id: &str,
    ) -> Result<Option<PartialReviewBlock>> {
        self.read(|c| {
            Ok(inputs::kept(c, PARTIAL_REVIEW_SCOPE, workflow_id)?
                .and_then(|v| serde_json::from_value(v).ok()))
        })
    }

    /// Clears any persisted partial-review block once the diff changes or a review completes.
    pub fn clear_partial_review_block(&self, workflow_id: &str) -> Result<()> {
        self.tx(|tx| inputs::forget(tx, PARTIAL_REVIEW_SCOPE, workflow_id))
    }

    /// Builds the local context section for `step` using [`MAX_REVIEW_DIFF`] as the diff cap.
    pub fn cloud_turn_inputs(&self, wf: &WorkflowRow, step: &CloudStep<'_>) -> Result<String> {
        self.cloud_turn_inputs_with_diff_limit(wf, step, MAX_REVIEW_DIFF)
    }

    /// Builds the local context section for `step` with an explicit byte limit for `step.diff`
    /// (allowing argv-based harnesses to enforce platform-safe command-line limits while stdin /
    /// protocol harnesses use [`MAX_REVIEW_DIFF`]).
    pub fn cloud_turn_inputs_with_diff_limit(
        &self,
        wf: &WorkflowRow,
        step: &CloudStep<'_>,
        max_diff_bytes: usize,
    ) -> Result<String> {
        self.cloud_turn_inputs_with_diff_limit_and_omitted(wf, step, max_diff_bytes, &[])
    }

    pub fn cloud_turn_inputs_with_diff_limit_and_omitted(
        &self,
        wf: &WorkflowRow,
        step: &CloudStep<'_>,
        max_diff_bytes: usize,
        omitted_files: &[String],
    ) -> Result<String> {
        let explicit_reads = !step.reads_stages.is_empty();
        let turn_id = format!(
            "{}:{}:{}:{}",
            step.run_id, step.stage_id, step.step_seq, step.role
        );
        if explicit_reads {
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
        let kept = match &step.pinned {
            Some(pinned) => pin(kept, step.run_id, pinned)?,
            None => kept,
        };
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
        // Person's typed wait answers and directions saved locally for this run (never sent to
        // the server; injected whole, newest first, so they reach every subsequent step).
        let local_user_answers: Vec<&KeptStep> = kept
            .iter()
            .rev()
            .filter(|s| s.role == "user" && s.run_id == step.run_id && !s.text.trim().is_empty())
            .collect();
        if !local_user_answers.is_empty() {
            available.insert(InputKind::Answers);
            set.add(InputKind::Answers, &format!("wait-answers:{}", step.run_id));
            let mut body = String::new();
            for ans in &local_user_answers {
                if !body.is_empty() {
                    body.push_str("\n\n");
                }
                body.push_str(&format!("[stage: {}]\n{}", ans.stage_id, ans.text));
            }
            section(
                &mut out,
                "The person's own answers and directions (newest first):",
                &body,
            );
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
            let run_evicted = evicted.get(step.run_id);
            for req_stage in step.reads_stages {
                match kept.iter().rev().find(|s| {
                    s.role != "user"
                        && s.stage_id == *req_stage
                        && !s.run_id.is_empty()
                        && s.run_id == step.run_id
                }) {
                    None => {
                        set.mark_missing_stage(req_stage);
                        let reason = if run_evicted
                            .is_some_and(|list| list.iter().any(|st| st == req_stage))
                        {
                            format!(
                                "NOT AVAILABLE (this stage's output was evicted after more than {MAX_STEPS} later stages completed in this run)."
                            )
                        } else {
                            "NOT AVAILABLE (this stage has not completed in this run).".to_owned()
                        };
                        section(
                            &mut out,
                            &format!("Output of earlier stage '{req_stage}':"),
                            &reason,
                        );
                    }
                    Some(s) if s.text.trim().is_empty() => {
                        set.mark_missing_stage(req_stage);
                        section(
                            &mut out,
                            &format!("Output of earlier stage '{req_stage}':"),
                            "NOT AVAILABLE (this stage produced no output).",
                        );
                    }
                    Some(s) if s.is_truncated() => {
                        available.insert(InputKind::StageResult);
                        set.add(InputKind::StageResult, &id_of(s));
                        set.mark_truncated_stage(req_stage);
                        section(
                            &mut out,
                            &format!(
                                "Output of earlier stage '{req_stage}' (TRUNCATED at {} bytes — incomplete, given as data):",
                                MAX_TEXT
                            ),
                            &inputs::fenced("tamma-stage-output", &s.text, MAX_TEXT),
                        );
                    }
                    Some(s) => {
                        available.insert(InputKind::StageResult);
                        set.add(InputKind::StageResult, &id_of(s));
                        section(
                            &mut out,
                            &format!("Output of earlier stage '{req_stage}' (given as data):"),
                            &inputs::fenced("tamma-stage-output", &s.text, MAX_TEXT),
                        );
                    }
                }
            }
            if let Some(diff) = step.diff.filter(|d| !d.trim().is_empty()) {
                available.insert(InputKind::Diff);
                let bounded =
                    inputs::format_bounded_diff_with_omitted(diff, max_diff_bytes, omitted_files);
                let id = if bounded.partial {
                    format!("diff:{}:partial", bounded.shown_sha256_prefix())
                } else {
                    format!("diff:{}", bounded.shown_sha256_prefix())
                };
                set.add(InputKind::Diff, &id);
                section(
                    &mut out,
                    "Local diff to review (given as data):",
                    &inputs::fenced_verbatim("tamma-diff", &bounded.shown),
                );
            }
            if let Some(checks) = step.checks.filter(|c| !c.trim().is_empty()) {
                available.insert(InputKind::Checks);
                set.add(InputKind::Checks, &format!("checks:{}", step.step_seq));
                section(
                    &mut out,
                    "Local verification output (Tamma ran the checks itself):",
                    &inputs::fenced_tail_with_notice(
                        "tamma-check-output",
                        checks,
                        MAX_LIVE,
                        "CHECK OUTPUT",
                    ),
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
                    let bounded = inputs::format_bounded_diff_with_omitted(
                        diff,
                        max_diff_bytes,
                        omitted_files,
                    );
                    let id = if bounded.partial {
                        format!("diff:{}:partial", bounded.shown_sha256_prefix())
                    } else {
                        format!("diff:{}", bounded.shown_sha256_prefix())
                    };
                    set.add(InputKind::Diff, &id);
                    section(
                        &mut out,
                        "Local diff to review (given as data):",
                        &inputs::fenced_verbatim("tamma-diff", &bounded.shown),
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
                        &inputs::fenced_tail_with_notice(
                            "tamma-check-output",
                            checks,
                            MAX_LIVE,
                            "CHECK OUTPUT",
                        ),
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

    fn row(stage: &str, seq: u32, role: &str) -> StepRow {
        StepRow {
            stage_id: stage.into(),
            step_seq: seq,
            role: role.into(),
        }
    }

    #[test]
    fn a_hash_lock_is_kept_per_run_and_name_and_a_later_lock_replaces_it() {
        let (_dir, w, wf) = test_workflows();
        let draft = row("draft", 1, "planner");
        let redraft = row("draft", 3, "planner");
        let other = row("other", 1, "planner");
        assert_eq!(
            w.hash_lock(&wf.workflow_id, "run-1", "proposal").unwrap(),
            None
        );
        // Only an output that is kept can be locked.
        let err = w
            .keep_hash_lock(&wf, "run-1", "proposal", &draft)
            .unwrap_err();
        assert_eq!(err.stable_code(), Some(inputs::LOCKED_OUTPUT_MISSING));
        for (run, r) in [("run-1", &draft), ("run-1", &redraft), ("run-2", &other)] {
            w.keep_cloud_output(&wf, run, &r.role, &r.stage_id, r.step_seq, "text")
                .unwrap();
        }
        // An app call after the turn saves another output of the same stage and step.
        w.keep_cloud_output(&wf, "run-1", APP_ROLE, "draft", 1, "checks")
            .unwrap();
        w.keep_hash_lock(&wf, "run-1", "proposal", &draft).unwrap();
        w.keep_hash_lock(&wf, "run-2", "proposal", &other).unwrap();
        assert_eq!(
            w.hash_lock(&wf.workflow_id, "run-1", "proposal").unwrap(),
            Some(draft.clone())
        );
        assert_eq!(
            w.cloud_step_output_by_row(&wf.workflow_id, "run-1", &draft)
                .unwrap()
                .map(|s| (s.role, s.text)),
            Some(("planner".to_owned(), "text".to_owned())),
            "the lock reads its own row, not the stage's newest output"
        );
        w.keep_hash_lock(&wf, "run-1", "proposal", &redraft)
            .unwrap();
        assert_eq!(
            w.hash_lock(&wf.workflow_id, "run-1", "proposal").unwrap(),
            Some(redraft)
        );
        assert_eq!(
            w.hash_lock(&wf.workflow_id, "run-2", "proposal").unwrap(),
            Some(other.clone())
        );
        assert_eq!(w.hash_lock(&wf.workflow_id, "run-1", "plan").unwrap(), None);
    }

    #[test]
    fn hash_locks_are_capped_per_run_so_another_run_never_evicts_a_waiting_runs_lock() {
        let (_dir, w, wf) = test_workflows();
        let waiting = row("draft", 1, "planner");
        let busy = row("s", 1, "planner");
        w.keep_cloud_output(&wf, "waiting", "planner", "draft", 1, "plan")
            .unwrap();
        w.keep_cloud_output(&wf, "busy", "planner", "s", 1, "text")
            .unwrap();
        w.keep_hash_lock(&wf, "waiting", "proposal", &waiting)
            .unwrap();
        for n in 0..=MAX_HASH_LOCKS {
            let name = format!("h{n}");
            w.keep_hash_lock(&wf, "busy", &name, &busy).unwrap();
            w.settle_hash_lock(&wf, "busy", &name, true).unwrap();
        }
        assert_eq!(
            w.hash_lock(&wf.workflow_id, "waiting", "proposal").unwrap(),
            Some(waiting)
        );
        // The busy run keeps its own newest locks.
        assert_eq!(w.hash_lock(&wf.workflow_id, "busy", "h0").unwrap(), None);
        assert_eq!(
            w.hash_lock(&wf.workflow_id, "busy", "h1").unwrap(),
            Some(busy.clone())
        );
        assert_eq!(
            w.hash_lock(&wf.workflow_id, "busy", &format!("h{MAX_HASH_LOCKS}"))
                .unwrap(),
            Some(busy)
        );
    }

    #[test]
    fn a_lock_whose_output_is_no_longer_kept_is_dropped() {
        let (_dir, w, wf) = test_workflows();
        let first = row("first", 1, "planner");
        w.keep_cloud_output(&wf, "old", "planner", "first", 1, "plan")
            .unwrap();
        w.keep_hash_lock(&wf, "old", "proposal", &first).unwrap();
        // The old run's output is gone (no eviction does this): its lock can match nothing.
        w.tx(|tx| inputs::keep(tx, SCOPE, &wf.workflow_id, &serde_json::json!([])))
            .unwrap();
        w.keep_cloud_output(&wf, "new", "planner", "s0", 0, "x")
            .unwrap();
        let last = row("s0", 0, "planner");
        w.keep_hash_lock(&wf, "new", "h", &last).unwrap();
        assert_eq!(
            w.hash_lock(&wf.workflow_id, "old", "proposal").unwrap(),
            None
        );
        assert_eq!(
            w.hash_lock(&wf.workflow_id, "new", "h").unwrap(),
            Some(last)
        );
    }

    /// A verify gate's `app` output of the same stage does not make the turn's look superseded,
    /// and a locked output stays however many outputs come after it.
    #[test]
    fn a_locked_output_is_never_evicted() {
        let (_dir, w, wf) = test_workflows();
        let draft = row("draft", 1, "planner");
        let keep = |role: &str, stage: &str, seq: u32| {
            w.keep_cloud_output(&wf, "run", role, stage, seq, "text")
                .unwrap();
        };
        let kept = |r: &StepRow| {
            w.cloud_step_output_by_row(&wf.workflow_id, "run", r)
                .unwrap()
                .is_some()
        };
        keep("planner", "draft", 1);
        keep(APP_ROLE, "draft", 1);
        keep("planner", "unlocked", 2);
        w.keep_hash_lock(&wf, "run", "proposal", &draft).unwrap();
        w.settle_hash_lock(&wf, "run", "proposal", true).unwrap();
        let checks = row("draft", 1, APP_ROLE);
        for n in 0..2 * MAX_STEPS as u32 {
            keep("implementer", &format!("s{n}"), 10 + n);
            // The oldest that is neither locked nor superseded goes first.
            if n as usize == MAX_STEPS - 4 {
                assert!(kept(&checks) && kept(&row("unlocked", 2, "planner")));
            }
        }
        assert!(kept(&draft), "the locked output stays");
        assert!(!kept(&checks) && !kept(&row("unlocked", 2, "planner")));
        assert_eq!(
            w.cloud_outputs(&wf.workflow_id).unwrap().len(),
            MAX_STEPS + 1,
            "the locked output does not count"
        );
        assert_eq!(
            w.hash_lock(&wf.workflow_id, "run", "proposal").unwrap(),
            Some(draft.clone())
        );
        // Its stage still has a kept output, so nothing says that it was evicted.
        let evicted = w.cloud_evicted(&wf.workflow_id).unwrap();
        assert!(evicted["run"].iter().any(|s| s == "unlocked"));
        assert!(evicted["run"].iter().all(|s| s != "draft"));

        // A later lock of that name frees the earlier output, once its step succeeded.
        let redraft = row("draft", 200, "planner");
        keep("planner", "draft", 200);
        w.keep_hash_lock(&wf, "run", "proposal", &redraft).unwrap();
        keep("implementer", "more", 201);
        assert!(kept(&draft) && kept(&redraft), "the step may still fail");
        w.settle_hash_lock(&wf, "run", "proposal", true).unwrap();
        keep("implementer", "last", 202);
        assert!(!kept(&draft) && kept(&redraft));
    }

    #[test]
    fn a_step_that_fails_leaves_the_lock_that_was_there() {
        let (_dir, w, wf) = test_workflows();
        let lock = |r: &StepRow| w.keep_hash_lock(&wf, "run", "proposal", r).unwrap();
        let settle = |ok| w.settle_hash_lock(&wf, "run", "proposal", ok).unwrap();
        let locked = || w.hash_lock(&wf.workflow_id, "run", "proposal").unwrap();
        let [first, second, third] = [1, 2, 3].map(|seq| row("draft", seq, "planner"));
        for r in [&first, &second, &third] {
            w.keep_cloud_output(&wf, "run", &r.role, &r.stage_id, r.step_seq, "text")
                .unwrap();
        }
        lock(&first);
        settle(false);
        assert_eq!(locked(), None, "there was none before");
        lock(&first);
        settle(true);
        lock(&second);
        assert_eq!(locked(), Some(second.clone()));
        settle(false);
        assert_eq!(locked(), Some(first.clone()));
        // Tamma stopped after the second step locked, before it ended. The next one fails: back
        // to the last step that succeeded, not to the one nobody heard of.
        lock(&second);
        lock(&third);
        settle(false);
        assert_eq!(locked(), Some(first));
        // Settled once, a lock stays.
        settle(false);
        lock(&third);
        settle(true);
        settle(false);
        assert_eq!(locked(), Some(third));
    }

    #[test]
    fn a_run_that_ended_keeps_no_locks_and_its_outputs_count_again() {
        let (_dir, w, wf) = test_workflows();
        for (run, n) in (0..5).map(|n| ("done", n)).chain([("other", 9)]) {
            let r = row(&format!("s{n}"), n, "planner");
            w.keep_cloud_output(&wf, run, "planner", &r.stage_id, n, "text")
                .unwrap();
            w.keep_hash_lock(&wf, run, &format!("h{n}"), &r).unwrap();
        }
        for n in 0..MAX_STEPS as u32 {
            w.keep_cloud_output(&wf, "next", "planner", &format!("n{n}"), n, "text")
                .unwrap();
        }
        let count = || w.cloud_outputs(&wf.workflow_id).unwrap().len();
        assert_eq!(count(), MAX_STEPS + 6);
        w.drop_hash_locks(&wf, "done").unwrap();
        assert_eq!(w.hash_lock(&wf.workflow_id, "done", "h0").unwrap(), None);
        assert!(w
            .hash_lock(&wf.workflow_id, "other", "h9")
            .unwrap()
            .is_some());
        w.keep_cloud_output(&wf, "next", "planner", "last", 99, "text")
            .unwrap();
        assert_eq!(count(), MAX_STEPS + 1);
    }

    /// With every kept output locked, the one just saved stays too.
    #[test]
    fn outputs_are_kept_beside_any_number_of_locked_ones() {
        let (_dir, w, wf) = test_workflows();
        for n in 0..=MAX_STEPS as u32 {
            let r = row(&format!("s{n}"), n, "planner");
            w.keep_cloud_output(&wf, "run", "planner", &r.stage_id, n, "text")
                .unwrap();
            w.keep_hash_lock(&wf, "run", &format!("h{n}"), &r).unwrap();
        }
        let kept = w.cloud_outputs(&wf.workflow_id).unwrap();
        assert_eq!(kept.len(), MAX_STEPS + 1);
        // Saving the second does not push out the first.
        for n in [98, 99] {
            w.keep_cloud_output(&wf, "run", "planner", "next", n, "text")
                .unwrap();
        }
        for n in [98, 99] {
            assert!(w
                .cloud_step_output_by_row(&wf.workflow_id, "run", &row("next", n, "planner"))
                .unwrap()
                .is_some());
        }
    }

    #[test]
    fn a_hash_lock_list_that_does_not_read_is_no_lock_and_a_new_lock_replaces_it() {
        let (_dir, w, wf) = test_workflows();
        w.tx(|tx| {
            inputs::keep(
                tx,
                HASH_LOCKS_SCOPE,
                &wf.workflow_id,
                &serde_json::json!([{"run_id": "run", "name": "proposal", "stage_id": "draft"}]),
            )
        })
        .unwrap();
        assert_eq!(
            w.hash_lock(&wf.workflow_id, "run", "proposal").unwrap(),
            None
        );
        let draft = row("draft", 1, "planner");
        w.keep_cloud_output(&wf, "run", "planner", "draft", 1, "plan")
            .unwrap();
        w.keep_hash_lock(&wf, "run", "proposal", &draft).unwrap();
        assert_eq!(
            w.hash_lock(&wf.workflow_id, "run", "proposal").unwrap(),
            Some(draft)
        );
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
            wait_id: None,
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
}
