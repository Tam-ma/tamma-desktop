//! Declarative engine >=3 local flow backend (`DeclarativeFlowBackend`).
//!
//! Runs any loaded [`SharedFlow`] containing `kind: "model"` stages (such as `adl.coding` v2.0.0
//! published to the Desktop flow store) through the exact same [`DevBackend`] / `devruns/driver.rs`
//! loop that drives Brain coding flows. No stage name is special in code: steps, bounds, retries,
//! `when` guards, and `on` routing all come from the pinned flow definition.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::receipt::{Status, StepReceipt};
use super::refusal::{self, Outcome, Routes, Settle, Target};
use super::{coding, DevAdvance, DevBackend, DevDecision, Kind, StartSpec, StepMeta};
use crate::engine::StageDef;
use crate::error::{Result, WorkflowError};
use crate::requirements::{ReqWait, RunContext, WaitChoice};
use crate::shared_flows::{FlowBounds, ModelTools, SharedFlow, FLOW_BOUNDS_CEILINGS};

pub const REASON_MAX_STEPS: &str = "max_steps";
pub const REASON_MAX_ROUNDS: &str = "max_rounds";
pub const REASON_MAX_REVIEW_ROUNDS: &str = "max_review_rounds";
pub const REASON_FLOW_ESCALATED: &str = "flow_escalated";
pub const REASON_VERIFY_REQUIRED: &str = "verify_required";

/// Pinned runtime state stored in the devrun's `bookmark_token` so a store refresh mid-run
/// never alters an active run's steps, version, or routing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeclarativeState {
    pub flow_id: String,
    pub flow_version: String,
    pub flow_sha256: String,
    pub stage_index: usize,
    pub step_seq: u32,
    pub steps_taken: u32,
    pub rounds: u32,
    pub review_rounds: u32,
    #[serde(default)]
    pub stage_attempts: BTreeMap<String, u32>,
    #[serde(default)]
    pub needs_design: bool,
    #[serde(default)]
    pub ui_changed: bool,
    #[serde(default)]
    pub last_verify_passed: bool,
    #[serde(default)]
    pub open_issues: Vec<String>,
    #[serde(default)]
    pub pending_wait: Option<String>,
    /// Extra budget granted when the Orchestrator chooses to continue after hitting a bound.
    #[serde(default)]
    pub extra_steps: u32,
    #[serde(default)]
    pub extra_rounds: u32,
    #[serde(default)]
    pub extra_review_rounds: u32,
    /// A dispute waiting for the Orchestrator to settle it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_refusal: Option<Settle>,
    /// Per stage: the subjects whose lifted refusal refunded an attempt (once each, and at
    /// most the stage's own attempt count).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub refunded: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct DeclarativeFlowBackend {
    flow: SharedFlow,
    kind: Kind,
    wait_secs: u64,
}

impl DeclarativeFlowBackend {
    pub fn new(flow: SharedFlow, kind: Kind, wait_secs: u64) -> Self {
        Self {
            flow,
            kind,
            wait_secs,
        }
    }

    /// A stage's own attempt count: its `max_attempts` from the flow, under the ceiling.
    fn attempts_of(stage: &StageDef) -> u32 {
        match stage {
            StageDef::Model { max_attempts, .. } => {
                max_attempts.unwrap_or(3).min(FLOW_BOUNDS_CEILINGS.3)
            }
            _ => 3,
        }
    }

    fn bounds(&self) -> (u32, u32, u32) {
        let (max_s_cap, max_r_cap, max_rev_cap, _) = FLOW_BOUNDS_CEILINGS;
        let b: FlowBounds = self.flow.bounds.clone().unwrap_or_default();
        (
            b.max_steps.unwrap_or(max_s_cap).min(max_s_cap),
            b.max_rounds.unwrap_or(max_r_cap).min(max_r_cap),
            b.max_review_rounds.unwrap_or(max_rev_cap).min(max_rev_cap),
        )
    }

    fn stage_matches_when(&self, stage: &StageDef, state: &DeclarativeState) -> bool {
        let when = match stage {
            StageDef::Model { when, .. } | StageDef::Action { when, .. } => when.as_deref(),
            _ => None,
        };
        match when.map(str::trim) {
            None | Some("") | Some("always") => true,
            Some("needs_design") => state.needs_design,
            Some("!needs_design") => !state.needs_design,
            Some("ui_changed") => state.ui_changed,
            Some("!ui_changed") => !state.ui_changed,
            Some("verify_failed") => !state.last_verify_passed,
            Some("verify_passed") => state.last_verify_passed,
            // Unknown condition fails closed (does not silently skip required safety stages,
            // runs the stage).
            Some(_) => true,
        }
    }

    fn next_matching_stage(&self, from: usize, state: &DeclarativeState) -> Option<usize> {
        (from..self.flow.stages.len())
            .find(|&idx| self.stage_matches_when(&self.flow.stages[idx], state))
    }

    fn stage_index_by_id(&self, id: &str) -> Option<usize> {
        self.flow.stages.iter().position(|s| s.id() == id)
    }

    fn first_verify_stage(&self) -> Option<usize> {
        self.flow.stages.iter().position(|s| {
            matches!(
                s,
                StageDef::Action { action, .. } if action == "verify_gate"
            )
        })
    }

    fn execute_decision(&self, stage: &StageDef, state: &DeclarativeState) -> Result<DevDecision> {
        match stage {
            StageDef::Model {
                stage_id,
                role,
                prompt,
                brief,
                reads_stages,
                tools,
                review,
                reuse_session,
                ..
            } => {
                let read_only = *review || matches!(tools, ModelTools::ReadOnly);
                Ok(DevDecision::Execute {
                    stage_id: stage_id.clone(),
                    step_seq: state.step_seq,
                    brief: brief.clone(),
                    round: state.rounds,
                    brain_role: Some(role.clone()),
                    file_issue: None,
                    // A flow step's reads go in `step_meta`.
                    reads_stages: Vec::new(),
                    step_meta: Some(StepMeta {
                        role: Some(role.clone()),
                        prompt_role: prompt.as_ref().map(|p| p.role.clone()),
                        prompt_action: prompt.as_ref().map(|p| p.action.clone()),
                        reads_stages: reads_stages.clone(),
                        is_review: *review,
                        read_only,
                        reuse_session: *reuse_session && !*review,
                        verify_checks: None,
                        git_action: None,
                        is_file_issue: false,
                    }),
                })
            }
            StageDef::Action {
                stage_id,
                action,
                params,
                ..
            } if action == "verify_gate" => {
                let mut checks: Vec<String> = params
                    .get("checks")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                if checks.is_empty() {
                    checks = vec!["test".into(), "lint".into()];
                }
                Ok(DevDecision::Execute {
                    stage_id: stage_id.clone(),
                    step_seq: state.step_seq,
                    brief: format!("Run verify_gate checks: {}", checks.join(", ")),
                    round: state.rounds,
                    brain_role: None,
                    file_issue: None,
                    // A flow step's reads go in `step_meta`.
                    reads_stages: Vec::new(),
                    step_meta: Some(StepMeta {
                        role: None,
                        prompt_role: None,
                        prompt_action: None,
                        reads_stages: Vec::new(),
                        is_review: false,
                        read_only: true,
                        reuse_session: false,
                        verify_checks: Some(checks),
                        git_action: None,
                        is_file_issue: false,
                    }),
                })
            }
            other => Err(WorkflowError::invalid(format!(
                "declarative flow {} has unsupported stage `{}`",
                self.flow.id,
                other.id()
            ))),
        }
    }

    fn orchestrator_wait(
        &self,
        state: &mut DeclarativeState,
        reason_code: &str,
        detail: String,
        now_ms: i64,
    ) -> DevAdvance {
        state.pending_wait = Some(reason_code.to_owned());
        let stage_id = self
            .flow
            .stages
            .get(state.stage_index)
            .map(|s| s.id().to_owned())
            .unwrap_or_else(|| "flow".into());
        let open_summary = if state.open_issues.is_empty() {
            detail
        } else {
            format!(
                "{detail}\nOpen items:\n- {}",
                state.open_issues.join("\n- ")
            )
        };
        let wait = ReqWait {
            wait_id: format!("flow-{}-{}-{}", reason_code, state.step_seq, state.rounds),
            stage_id,
            kind: "question".into(),
            reason_code: Some(reason_code.to_owned()),
            question: open_summary,
            options: vec![
                WaitChoice::new(coding::CHOICE_RETRY, "Continue with direction"),
                WaitChoice::new(coding::CHOICE_ABORT, "Stop"),
            ],
            questions: Vec::new(),
            action_key: None,
            assumed: false,
            assumption_reason: None,
            expires_at_ms: Some(
                now_ms.saturating_add((self.wait_secs as i64).saturating_mul(1_000)),
            ),
        };
        DevAdvance {
            token: serde_json::to_string(state).expect("DeclarativeState serializes"),
            decision: DevDecision::Await(wait),
            remote_run_id: None,
            stale: false,
        }
    }

    fn outcome_key(stage: &StageDef, receipt: &StepReceipt) -> &'static str {
        match stage {
            StageDef::Action { action, .. } if action == "verify_gate" => {
                if receipt.status == Status::Blocked {
                    "blocked"
                } else if receipt.status == Status::Succeeded && receipt.tests_passed != Some(false)
                {
                    "passed"
                } else {
                    "failed"
                }
            }
            StageDef::Model { review: true, .. } => {
                if receipt.status == Status::Blocked {
                    "blocked"
                } else if receipt.status == Status::Failed {
                    "failed"
                } else if receipt.review_approved == Some(true)
                    && receipt
                        .review_issues
                        .as_ref()
                        .is_none_or(|list| !list.iter().any(|i| i.is_blocking()))
                {
                    "approved"
                } else {
                    "needs_revision"
                }
            }
            _ => match receipt.status {
                Status::Succeeded => "succeeded",
                Status::NeedsRevision => "needs_revision",
                Status::Blocked => "blocked",
                Status::Failed => "failed",
            },
        }
    }
}

impl DevBackend for DeclarativeFlowBackend {
    fn kind(&self) -> Kind {
        self.kind
    }

    fn workflow_id(&self) -> &'static str {
        self.kind.local_workflow_id()
    }

    fn engine(&self) -> &'static str {
        "local"
    }

    fn start(
        &self,
        _run_id: &str,
        _ctx: &RunContext,
        spec: &StartSpec,
        _now_ms: i64,
    ) -> Result<DevAdvance> {
        let needs_design = spec.direct_fix_reason.is_none()
            && !spec.single_session
            && spec.labels.iter().any(|l| {
                l.eq_ignore_ascii_case("needs_design") || l.eq_ignore_ascii_case("tamma:design")
            });
        let mut state = DeclarativeState {
            flow_id: self.flow.id.clone(),
            flow_version: self.flow.version.to_string(),
            flow_sha256: self.flow.sha256.clone(),
            stage_index: 0,
            step_seq: 1,
            steps_taken: 0,
            rounds: 0,
            review_rounds: 0,
            stage_attempts: BTreeMap::new(),
            needs_design,
            ui_changed: false,
            last_verify_passed: false,
            open_issues: Vec::new(),
            pending_wait: None,
            extra_steps: 0,
            extra_rounds: 0,
            extra_review_rounds: 0,
            pending_refusal: None,
            refunded: BTreeMap::new(),
        };
        let Some(first) = self.next_matching_stage(0, &state) else {
            return Err(WorkflowError::invalid(format!(
                "declarative flow {} has no runnable start stage",
                self.flow.id
            )));
        };
        state.stage_index = first;
        let decision = self.execute_decision(&self.flow.stages[first], &state)?;
        Ok(DevAdvance {
            token: serde_json::to_string(&state)?,
            decision,
            remote_run_id: None,
            stale: false,
        })
    }

    fn next_step(
        &self,
        token: &str,
        step_seq: u32,
        stage_id: &str,
        receipt: &StepReceipt,
        now_ms: i64,
    ) -> Result<DevAdvance> {
        let mut state: DeclarativeState = serde_json::from_str(token)
            .map_err(|e| WorkflowError::invalid(format!("invalid declarative flow token: {e}")))?;
        let Some(current) = self.flow.stages.get(state.stage_index) else {
            return Err(WorkflowError::invalid(
                "declarative flow stage out of range",
            ));
        };
        if current.id() != stage_id || state.step_seq != step_seq {
            let decision = self.execute_decision(current, &state)?;
            return Ok(DevAdvance {
                token: token.to_owned(),
                decision,
                remote_run_id: None,
                stale: true,
            });
        }

        state.steps_taken = state.steps_taken.saturating_add(1);
        let outcome = Self::outcome_key(current, receipt);

        // Any step (model, review, or action) that actually changed the worktree invalidates
        // prior verification and propagates UI change tracking (never derived from stage name
        // or tool flag).
        if receipt.worktree_changed {
            state.last_verify_passed = false;
        }
        if receipt.ui_changed {
            state.ui_changed = true;
        }

        // Update tracked flow facts from Tamma's own receipt (never from stage names).
        match current {
            StageDef::Action { action, .. } if action == "verify_gate" => {
                state.last_verify_passed = outcome == "passed" && !receipt.worktree_changed;
            }
            StageDef::Model { review: true, .. } => {
                state.review_rounds = state.review_rounds.saturating_add(1);
                if outcome == "approved" {
                    state.open_issues.clear();
                } else {
                    state.open_issues = receipt
                        .review_issues
                        .as_ref()
                        .into_iter()
                        .flatten()
                        .map(|i| format!("[{}/{}] {}", i.severity, i.category, i.id))
                        .collect();
                }
            }
            _ => {}
        }

        let max_attempts = Self::attempts_of(current);
        let on_map = match current {
            StageDef::Model { on, .. } | StageDef::Action { on, .. } => on,
            _ => unreachable!(),
        };

        // A dispute Tamma checked spends no attempt. Lifted, Tamma settles it and the attempt
        // the refusal spent is refunded: once per subject, and at most as often as the stage
        // has attempts (after that a lift still corrects the result, the attempt stays spent).
        // Upheld, or inconclusive with a real choice, the Orchestrator settles it. Otherwise
        // the refusal stands, nobody is asked, and the stage runs again as a normal retry.
        if let Some(settle) = receipt.refusal.clone() {
            let stage = current.id().to_owned();
            if settle.verdict == refusal::Verdict::Lifted {
                let refunded = state.refunded.entry(stage.clone()).or_default();
                if !refunded.contains(&settle.subject_sha256)
                    && refunded.len() < max_attempts as usize
                {
                    refunded.push(settle.subject_sha256.clone());
                    if let Some(count) = state.stage_attempts.get_mut(&stage) {
                        *count = count.saturating_sub(1);
                    }
                }
                return self.refusal_route(state, Outcome::RefusalWrong, &settle, None, now_ms);
            }
            if settle.asks() {
                return self.refusal_wait(state, settle, now_ms);
            }
            return self.advance_to(state, &stage, &stage, now_ms);
        }

        let explicit_target = on_map
            .get(outcome)
            .or_else(|| {
                (outcome == "needs_revision")
                    .then(|| on_map.get("changes_requested"))
                    .flatten()
            })
            .or_else(|| on_map.get("default"))
            .map(String::as_str);

        let target = match explicit_target {
            Some(t) => t,
            None => match outcome {
                "succeeded" | "approved" | "passed" => "next",
                "needs_revision" | "failed" => {
                    let count = state
                        .stage_attempts
                        .entry(current.id().to_owned())
                        .or_insert(0);
                    *count = count.saturating_add(1);
                    if *count < max_attempts {
                        current.id()
                    } else {
                        "escalate"
                    }
                }
                _ => "escalate",
            },
        };

        if target == "escalate" {
            let detail = receipt
                .notes
                .as_deref()
                .filter(|n| !n.trim().is_empty())
                .map(|n| format!(" ({n})"))
                .unwrap_or_default();
            return Ok(self.orchestrator_wait(
                &mut state,
                REASON_FLOW_ESCALATED,
                format!("Step `{stage_id}` ended with `{outcome}`{detail} and requested Orchestrator direction."),
                now_ms,
            ));
        }
        self.advance_to(state, stage_id, target, now_ms)
    }

    fn respond(
        &self,
        token: &str,
        _wait_id: &str,
        choice: &str,
        answer: Option<&str>,
        _answered_by: Option<&str>,
        now_ms: i64,
    ) -> Result<DevAdvance> {
        let mut state: DeclarativeState = serde_json::from_str(token)
            .map_err(|e| WorkflowError::invalid(format!("invalid declarative flow token: {e}")))?;
        if choice == coding::CHOICE_ABORT {
            return Ok(DevAdvance {
                token: serde_json::to_string(&state)?,
                decision: DevDecision::Halt {
                    code: "stopped".into(),
                    message: "Stopped at Orchestrator direction.".into(),
                },
                remote_run_id: None,
                stale: false,
            });
        }
        // A dispute: only an outcome the measurements allow is applied.
        if let Some(settle) = state.pending_refusal.take() {
            let outcome = Outcome::parse(choice)
                .filter(|o| settle.choices.contains(o))
                .ok_or_else(|| {
                    WorkflowError::invalid(format!(
                        "{}: Tamma's measurements do not allow that outcome for this refusal.",
                        refusal::OUTCOME_NOT_ALLOWED
                    ))
                })?;
            state.pending_wait = None;
            return self.refusal_route(state, outcome, &settle, answer, now_ms);
        }
        // Orchestrator chose to continue with direction: extend the bound that triggered and
        // resume at the current stage (or first stage if recovering from verify_required).
        match state.pending_wait.take().as_deref() {
            Some(REASON_MAX_STEPS) => state.extra_steps = state.extra_steps.saturating_add(10),
            Some(REASON_MAX_ROUNDS) => state.extra_rounds = state.extra_rounds.saturating_add(2),
            Some(REASON_MAX_REVIEW_ROUNDS) => {
                state.extra_review_rounds = state.extra_review_rounds.saturating_add(2)
            }
            _ => {
                state.stage_attempts.clear();
            }
        }
        state.step_seq = state.step_seq.saturating_add(1);
        let stage = self
            .flow
            .stages
            .get(state.stage_index)
            .ok_or_else(|| WorkflowError::invalid("declarative flow stage out of range"))?;
        let decision = self.execute_decision(stage, &state)?;
        Ok(DevAdvance {
            token: serde_json::to_string(&state)?,
            decision,
            remote_run_id: None,
            stale: false,
        })
    }

    fn cancel(&self, token: &str) -> Result<DevAdvance> {
        Ok(DevAdvance {
            token: token.to_owned(),
            decision: DevDecision::Halt {
                code: "cancelled".into(),
                message: "Cancelled.".into(),
            },
            remote_run_id: None,
            stale: false,
        })
    }
}

impl DeclarativeFlowBackend {
    /// Goes from step `stage_id` to `target` (`complete`, `next` or a step id), within the
    /// flow's bounds: hitting any bound goes to the Orchestrator with what is still open rather
    /// than ending the work silently.
    fn advance_to(
        &self,
        mut state: DeclarativeState,
        stage_id: &str,
        target: &str,
        now_ms: i64,
    ) -> Result<DevAdvance> {
        let (max_steps, max_rounds, max_review_rounds) = self.bounds();
        let next_idx = match target {
            "complete" => {
                if !state.last_verify_passed {
                    if let Some(verify_idx) = self.first_verify_stage() {
                        Some(verify_idx)
                    } else {
                        return Ok(self.orchestrator_wait(
                            &mut state,
                            REASON_VERIFY_REQUIRED,
                            "Cannot deliver while verify_gate has not passed on the current worktree."
                                .into(),
                            now_ms,
                        ));
                    }
                } else {
                    return Ok(DevAdvance {
                        token: serde_json::to_string(&state)?,
                        decision: DevDecision::Complete {
                            body: json!({
                                "flow_id": state.flow_id,
                                "flow_version": state.flow_version,
                                "flow_sha256": state.flow_sha256,
                                "steps": state.steps_taken,
                                "verified": true,
                            }),
                        },
                        remote_run_id: None,
                        stale: false,
                    });
                }
            }
            "next" => match self.next_matching_stage(state.stage_index + 1, &state) {
                Some(idx) => Some(idx),
                None => {
                    if !state.last_verify_passed {
                        if let Some(verify_idx) = self.first_verify_stage() {
                            Some(verify_idx)
                        } else {
                            return Ok(self.orchestrator_wait(
                                &mut state,
                                REASON_VERIFY_REQUIRED,
                                "Cannot deliver while verify_gate has not passed on the current worktree."
                                    .into(),
                                now_ms,
                            ));
                        }
                    } else {
                        return Ok(DevAdvance {
                            token: serde_json::to_string(&state)?,
                            decision: DevDecision::Complete {
                                body: json!({
                                    "flow_id": state.flow_id,
                                    "flow_version": state.flow_version,
                                    "flow_sha256": state.flow_sha256,
                                    "steps": state.steps_taken,
                                    "verified": true,
                                }),
                            },
                            remote_run_id: None,
                            stale: false,
                        });
                    }
                }
            },
            named => self.stage_index_by_id(named),
        };

        let Some(next_idx) = next_idx else {
            return Ok(self.orchestrator_wait(
                &mut state,
                REASON_FLOW_ESCALATED,
                format!("Step `{stage_id}` routed to unknown target `{target}`."),
                now_ms,
            ));
        };

        if next_idx <= state.stage_index {
            state.rounds = state.rounds.saturating_add(1);
        }

        let step_cap = max_steps.saturating_add(state.extra_steps);
        if state.steps_taken >= step_cap {
            return Ok(self.orchestrator_wait(
                &mut state,
                REASON_MAX_STEPS,
                format!("Reached max_steps ({step_cap}) after step `{stage_id}`."),
                now_ms,
            ));
        }
        let round_cap = max_rounds.saturating_add(state.extra_rounds);
        if state.rounds >= round_cap {
            return Ok(self.orchestrator_wait(
                &mut state,
                REASON_MAX_ROUNDS,
                format!("Reached max_rounds ({round_cap}) after step `{stage_id}`."),
                now_ms,
            ));
        }
        let review_cap = max_review_rounds.saturating_add(state.extra_review_rounds);
        if state.review_rounds >= review_cap
            && matches!(
                self.flow.stages.get(next_idx),
                Some(StageDef::Model { review: true, .. })
            )
        {
            return Ok(self.orchestrator_wait(
                &mut state,
                REASON_MAX_REVIEW_ROUNDS,
                format!("Reached max_review_rounds ({review_cap}) before another review round."),
                now_ms,
            ));
        }

        state.stage_index = next_idx;
        state.step_seq = state.step_seq.saturating_add(1);
        let decision = self.execute_decision(&self.flow.stages[next_idx], &state)?;
        Ok(DevAdvance {
            token: serde_json::to_string(&state)?,
            decision,
            remote_run_id: None,
            stale: false,
        })
    }

    /// Starts what the flow's `refusal_routes` names for `outcome`, spending no attempt. The
    /// Orchestrator's `direction` goes with the step the work goes to; the person's card
    /// carries what Tamma refused, what the agent says and what Tamma measured.
    fn refusal_route(
        &self,
        state: DeclarativeState,
        outcome: Outcome,
        settle: &Settle,
        direction: Option<&str>,
        now_ms: i64,
    ) -> Result<DevAdvance> {
        let none = BTreeMap::new();
        let routes = Routes(self.flow.refusal_routes.as_ref().unwrap_or(&none));
        let current = self
            .flow
            .stages
            .get(state.stage_index)
            .ok_or_else(|| WorkflowError::invalid("declarative flow stage out of range"))?;
        let stage_id = current.id().to_owned();
        let advance = match routes.target_for(outcome, settle.tests_edited) {
            Target::Person => {
                return Ok(DevAdvance {
                    token: serde_json::to_string(&state)?,
                    decision: DevDecision::Escalate {
                        stage_id,
                        reason_code: refusal::REASON_UNSETTLED.into(),
                        message: settle.card.clone(),
                    },
                    remote_run_id: None,
                    stale: false,
                });
            }
            Target::SameStage => self.advance_to(state, &stage_id, &stage_id, now_ms)?,
            Target::Continue => {
                let next = match current {
                    StageDef::Model { on, .. } | StageDef::Action { on, .. } => {
                        on.get("succeeded").cloned()
                    }
                    _ => None,
                }
                .unwrap_or_else(|| "next".into());
                self.advance_to(state, &stage_id, &next, now_ms)?
            }
            Target::Stage(id) => self.advance_to(state, &stage_id, &id, now_ms)?,
        };
        Ok(with_direction(advance, direction))
    }

    /// Holds the run for the Orchestrator to settle a dispute Tamma checked: its choices are
    /// the outcomes the measurements allow, and stopping.
    fn refusal_wait(
        &self,
        mut state: DeclarativeState,
        settle: Settle,
        now_ms: i64,
    ) -> Result<DevAdvance> {
        let stage_id = self
            .flow
            .stages
            .get(state.stage_index)
            .map(|s| s.id().to_owned())
            .unwrap_or_else(|| "flow".into());
        let mut options = refusal::wait_choices(&settle.choices);
        options.push(WaitChoice::new(coding::CHOICE_ABORT, "Stop"));
        let wait = ReqWait {
            wait_id: format!("flow-{}-{}", settle.dispute_id, state.step_seq),
            stage_id,
            kind: "question".into(),
            reason_code: Some(refusal::REASON_DISPUTED.to_owned()),
            question: settle.card.clone(),
            options,
            questions: Vec::new(),
            action_key: None,
            assumed: false,
            assumption_reason: None,
            expires_at_ms: Some(
                now_ms.saturating_add((self.wait_secs as i64).saturating_mul(1_000)),
            ),
        };
        state.pending_wait = Some(refusal::REASON_DISPUTED.to_owned());
        state.pending_refusal = Some(settle);
        Ok(DevAdvance {
            token: serde_json::to_string(&state)?,
            decision: DevDecision::Await(wait),
            remote_run_id: None,
            stale: false,
        })
    }
}

/// `advance` with the Orchestrator's direction added to the brief of the step it runs next.
fn with_direction(mut advance: DevAdvance, direction: Option<&str>) -> DevAdvance {
    if let (DevDecision::Execute { brief, .. }, Some(d)) = (
        &mut advance.decision,
        direction.map(str::trim).filter(|d| !d.is_empty()),
    ) {
        brief.push_str("\n\nThe Orchestrator's direction for this step: ");
        brief.push_str(d);
    }
    advance
}
