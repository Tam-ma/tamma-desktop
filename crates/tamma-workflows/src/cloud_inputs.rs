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
pub const MAX_STEPS: usize = 32;
/// The most of one step output kept.
pub const MAX_TEXT: usize = 64 * 1024;
/// The most stage ids a step may list in `reads_stages`.
pub const MAX_READS_STAGES: usize = 8;
/// The most of a diff or a check output one step gets.
const MAX_LIVE: usize = 48 * 1024;

/// One step output kept on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptStep {
    pub role: String,
    pub stage_id: String,
    pub step_seq: u32,
    pub text: String,
    /// True when the original step output exceeded [`MAX_TEXT`] and was truncated when stored.
    #[serde(default)]
    pub truncated: bool,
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
            let truncated = text.len() > MAX_TEXT;
            steps.push(KeptStep {
                role: role.to_owned(),
                stage_id: stage_id.to_owned(),
                step_seq,
                text: cut(text, MAX_TEXT),
                truncated,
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
        let explicit_reads = !step.reads_stages.is_empty();
        if explicit_reads {
            validate_reads_stages(step.stage_id, step.reads_stages)?;
        }
        let asked = self.request_inputs(wf)?;
        let kept = self.cloud_outputs(&wf.workflow_id)?;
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
            for req_stage in step.reads_stages {
                match kept.iter().rev().find(|s| s.stage_id == *req_stage) {
                    None => {
                        set.mark_missing_stage(req_stage);
                        section(
                            &mut out,
                            &format!("Output of earlier stage '{req_stage}':"),
                            "NOT AVAILABLE (this stage has not completed in this run).",
                        );
                    }
                    Some(s) if s.truncated || s.text.ends_with("\n…[cut]") => {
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
        if explicit_reads && step.mutating {
            if !set.missing_stages().is_empty() {
                return Err(crate::error::WorkflowError::coded(
                    tamma_core::ErrorCode::Conflict,
                    inputs::STAGE_OUTPUT_MISSING,
                    format!(
                        "The {} step changes state and requires output from earlier stage(s) ({}), which have not completed in this run.",
                        inputs::safe_id(step.stage_id),
                        set.missing_stages().join(", ")
                    ),
                )
                .with_data(serde_json::json!({
                    "code": inputs::STAGE_OUTPUT_MISSING,
                    "stage": inputs::safe_id(step.stage_id),
                    "missing_stages": set.missing_stages(),
                })));
            }
            if !set.truncated_stages().is_empty() {
                return Err(crate::error::WorkflowError::coded(
                    tamma_core::ErrorCode::Conflict,
                    inputs::STAGE_OUTPUT_TRUNCATED,
                    format!(
                        "The {} step changes state and requires output from earlier stage(s) ({}), whose stored output was truncated at {} bytes.",
                        inputs::safe_id(step.stage_id),
                        set.truncated_stages().join(", "),
                        MAX_TEXT
                    ),
                )
                .with_data(serde_json::json!({
                    "code": inputs::STAGE_OUTPUT_TRUNCATED,
                    "stage": inputs::safe_id(step.stage_id),
                    "truncated_stages": set.truncated_stages(),
                })));
            }
        }
        Ok(out)
    }
}

fn validate_reads_stages(current_stage: &str, reads_stages: &[String]) -> Result<()> {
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
