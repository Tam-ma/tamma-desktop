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
/// The definition the issue-cycle steps are checked and recorded against.
pub const DEFINITION: &str = "desktop-issue-cycle";
/// The most step outputs kept per work run (the newest).
const MAX_STEPS: usize = 32;
/// The most of one step output kept.
const MAX_TEXT: usize = 64 * 1024;
/// The most of a diff or a check output one step gets.
const MAX_LIVE: usize = 48 * 1024;

/// One step output kept on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptStep {
    pub role: String,
    pub stage_id: String,
    pub step_seq: u32,
    pub text: String,
}

/// What a step runs as, and what only the executor holds right now: the change and Tamma's
/// own check output of it.
#[derive(Debug, Clone, Copy)]
pub struct CloudStep<'a> {
    /// The role the step runs as (`planner`, `tester`, `implementer`, `repairer`, `reviewer`).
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
}

fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…[cut]", &text[..end])
}

/// The plan a planner step produced (its `clarify` step is a summary, not a plan).
fn is_plan(s: &KeptStep) -> bool {
    s.role == "planner" && s.stage_id != "clarify"
}

impl Workflows {
    /// Keeps one step's output (the text the server only has a hash of) for later steps.
    pub fn keep_cloud_output(
        &self,
        wf: &WorkflowRow,
        role: &str,
        stage_id: &str,
        step_seq: u32,
        text: &str,
    ) -> Result<()> {
        self.tx(|tx| {
            let mut steps: Vec<KeptStep> = inputs::kept(tx, SCOPE, &wf.workflow_id)?
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            steps.retain(|s| !(s.stage_id == stage_id && s.step_seq == step_seq && s.role == role));
            steps.push(KeptStep {
                role: role.to_owned(),
                stage_id: stage_id.to_owned(),
                step_seq,
                text: cut(text, MAX_TEXT),
            });
            if steps.len() > MAX_STEPS {
                let extra = steps.len() - MAX_STEPS;
                steps.drain(..extra);
            }
            inputs::keep(tx, SCOPE, &wf.workflow_id, &serde_json::to_value(&steps)?)
        })
    }

    /// The step outputs kept for a work run, oldest first.
    pub fn cloud_outputs(&self, workflow_id: &str) -> Result<Vec<KeptStep>> {
        Ok(self
            .read(|c| inputs::kept(c, SCOPE, workflow_id))?
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default())
    }

    /// The text every issue-cycle step this computer runs adds to the server's brief: the
    /// request, the person's answers and the approved requirements, then what the step's role
    /// needs from earlier steps, the change and Tamma's own checks. Fails closed when a needed
    /// input the run has would be left out; records the step's input set.
    pub fn cloud_turn_inputs(&self, wf: &WorkflowRow, step: &CloudStep<'_>) -> Result<String> {
        let asked = self.request_inputs(wf)?;
        let kept = self.cloud_outputs(&wf.workflow_id)?;
        let mut set = InputSet::new(DEFINITION, step.stage_id, step.role)
            .with_policy_stage(step.role)
            .with_brain_role(Some(step.role));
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
        let wants = |k: InputKind| inputs::needs(DEFINITION, step.role).contains(&k);
        let id_of = |s: &KeptStep| format!("tamma-ai:{}:{}:{}", s.role, s.stage_id, s.step_seq);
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
        set.enforce(&available)?;
        let turn_id = format!(
            "{}:{}:{}:{}",
            step.run_id, step.stage_id, step.step_seq, step.role
        );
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
        Ok(out)
    }
}
