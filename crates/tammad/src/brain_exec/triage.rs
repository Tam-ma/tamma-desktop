//! `desktop-triage` steps (Tam-ma/tamma #608) on this computer.
//!
//! * `triage.mark` / `triage.unmark` set and clear Tamma's `tamma:triaging` marker. Ownership
//!   is recorded in `triage_markers` only when Desktop itself added the marker, and the unmark
//!   removes only a marker Desktop owns: a marker a person (or another runner) added stays.
//! * `labels.write` adds the decided `tamma:` labels; `split.create` files the proposed
//!   sub-issues. Both are tracker writes behind the `agent-action:triage-issue` gate.
//! * Every other stage is one read-only provider turn in the run's own worktree. The issue's
//!   text reaches only the local model (fenced as untrusted data); the turn's answer is mapped
//!   onto the closed [`TriageReceipt`] vocabulary, and the driver sends it through the #187
//!   allowlist (`build_desktop_triage_receipt`). Issue titles, bodies, paths and human labels
//!   never leave this computer.

use serde_json::Value;
use tamma_brain_client::protocol::{ExactCall, Role};
use tamma_brain_client::triage::{allow_tamma_label, TriageReceipt, ALLOWED_KINDS};
use tamma_brain_client::{CallOutcome, CallStatus, StepContext};
use tamma_workflows::decision::CHOICE_SPLIT;
use tamma_workflows::engine::WorkflowRow;
use tamma_workflows::issues::IssueRef;
use tamma_workflows::triage_markers::{TriageChild, MAX_TRIAGE_CHILDREN};
use zeroize::Zeroizing;

use super::{turn_restriction_gap, DaemonExecutor, Delivery, TurnPermissions};

/// The governance action every tracker write of a triage run goes through.
const TRIAGE_ACTION: &str = "agent-action:triage-issue";

/// Adding or removing labels on the issue (`tracker.issue.label`, level 55): `triage.mark`
/// and `labels.write` also need it, so a low dial or a rule on tracker writes asks first.
const LABEL_ACTION: &str = "effect:git.issue.labels.set";

/// Filing an issue (`tracker.issue.create`, level 65): `split.create` also needs it.
const CREATE_ACTION: &str = "tool:issue.create";

/// The one label triage writes when it reached `labels.write` without a decision.
const ERROR_LABEL: &str = "tamma:error";

/// Longest sub-issue title and body a split files.
const MAX_CHILD_TITLE: usize = 256;
const MAX_CHILD_BODY: usize = 8000;

/// The issue a `desktop-triage` run triages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TriageTarget {
    pub project_id: String,
    pub issue: IssueRef,
}

impl TriageTarget {
    /// The issue a work run names in its `triage_issue` parameter.
    pub(crate) fn from_workflow(wf: Option<&WorkflowRow>) -> Option<Self> {
        let wf = wf?;
        let raw = wf.params["triage_issue"].as_str()?;
        Some(TriageTarget {
            project_id: wf.project_id.clone(),
            issue: IssueRef::parse(raw).ok()?,
        })
    }
}

/// What earlier triage steps decided, kept on this computer for the later ones.
#[derive(Debug, Default)]
pub(crate) struct TriageLocal {
    decision: TriageReceipt,
    children: Vec<TriageChild>,
    /// Which `split.decompose` answer `children` holds (part of each sub-issue's command id).
    round: u32,
    filed: Option<u32>,
}

impl TriageLocal {
    /// Forgets the drafted decision (kind, priority, automation, split, cause): a draft that
    /// failed or that a review rejected must never reach `labels.write`.
    fn drop_draft(&mut self) {
        self.decision = TriageReceipt {
            clarity: self.decision.clarity.take(),
            ..Default::default()
        };
    }
}

/// What a triage stage asks its local turn to return, in the closed vocabulary.
fn stage_instructions(stage: &str) -> Option<String> {
    Some(match stage {
        "ambiguity.score" => r#"

Return a JSON object: {"clarity": "clear" | "ambiguous"}."#
            .to_owned(),
        "decision.draft" => format!(
            r#"

Return a JSON object with:
- "kind": one of {}
- "priority": "p0", "p1", "p2" or "p3"
- "automation": "auto", "assist" or "needs-human"
- "size": "small", "medium" or "large": how much work the issue is for one run
- "split": true when the issue should be split into sub-issues, else false
- "cause_unknown": true for a bug whose cause is not known, else false"#,
            ALLOWED_KINDS
                .iter()
                .map(|k| format!("\"{k}\""))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        "split.decompose" => format!(
            r#"

Return a JSON object: {{"children": [{{"title": string, "body": string}}]}} with 2 to {MAX_TRIAGE_CHILDREN} sub-issues."#
        ),
        _ => return None,
    })
}

/// The JSON object a turn answered with: the whole output, or its outermost `{…}`.
fn output_json(bytes: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(bytes).ok()?;
    if let Ok(v) = serde_json::from_str::<Value>(text.trim()) {
        return v.is_object().then_some(v);
    }
    let (start, end) = (text.find('{')?, text.rfind('}')?);
    serde_json::from_str::<Value>(text.get(start..=end)?)
        .ok()
        .filter(Value::is_object)
}

/// The closed-vocabulary fields a turn's answer carries, at its top level or under `triage`.
fn triage_of(v: &Value) -> Option<TriageReceipt> {
    TriageReceipt::from_allowlisted_json(v.get("triage").unwrap_or(v))
}

fn children_of(v: &Value) -> Vec<TriageChild> {
    v["children"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|c| {
                    let title: String = c["title"]
                        .as_str()?
                        .trim()
                        .chars()
                        .take(MAX_CHILD_TITLE)
                        .collect();
                    let body: String = c["body"]
                        .as_str()
                        .unwrap_or_default()
                        .trim()
                        .chars()
                        .take(MAX_CHILD_BODY)
                        .collect();
                    (!title.is_empty()).then_some(TriageChild { title, body })
                })
                .take(MAX_TRIAGE_CHILDREN)
                .collect()
        })
        .unwrap_or_default()
}

/// The `tamma:` labels a decision writes, or `tamma:error` when there is no decision.
pub(crate) fn decision_labels(d: &TriageReceipt) -> Vec<String> {
    let clean = d.sanitize().unwrap_or_default();
    let mut labels = match (&clean.kind, &clean.automation) {
        (Some(kind), Some(automation)) => {
            let mut l = vec![format!("tamma:{kind}")];
            if let Some(p) = &clean.priority {
                l.push(format!("tamma:{p}"));
            }
            l.push(format!("tamma:{automation}"));
            if clean.split == Some(true) {
                l.push("tamma:split".into());
            }
            if clean.cause_unknown == Some(true) {
                l.push("tamma:cause-unknown".into());
            }
            l
        }
        _ => vec![ERROR_LABEL.to_owned()],
    };
    labels.retain(|l| allow_tamma_label(l).is_some());
    labels
}

fn needs_revision() -> CallOutcome {
    CallOutcome {
        status: CallStatus::NeedsRevision,
        note: Some("step.failed".into()),
        ..Default::default()
    }
}

impl DaemonExecutor {
    /// One call of a `desktop-triage` stage.
    pub(super) fn triage_call(
        &self,
        ctx: &StepContext<'_>,
        call: &ExactCall,
        delivery: &mut Delivery,
    ) -> CallOutcome {
        match ctx.directive.stage_id.as_str() {
            "triage.mark" => self.triage_mark(ctx),
            "triage.unmark" => self.triage_unmark(ctx),
            "labels.write" => self.triage_labels_write(ctx),
            "split.create" => self.triage_split_create(ctx),
            _ => match call {
                ExactCall::ProviderTurn {
                    role,
                    allowed_tools,
                    max_turns,
                    ..
                } => match turn_restriction_gap(allowed_tools, *max_turns) {
                    Some(reason) => CallOutcome::blocked(reason),
                    None => self.triage_turn(ctx, *role, allowed_tools, *max_turns, delivery),
                },
                // Triage never touches the project's Git state, checks or tools.
                _ => CallOutcome::blocked("governance.denied"),
            },
        }
    }

    fn triage_state(&self) -> std::sync::MutexGuard<'_, TriageLocal> {
        self.triage_state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every action a tracker write needs, asked in order; the first refusal stops.
    fn allowed_all(&self, ctx: &StepContext<'_>, actions: &[(&str, &str)]) -> bool {
        actions
            .iter()
            .all(|(action, title)| self.allowed(ctx, action, title))
    }

    /// `triage.mark`: adds `tamma:triaging`, recording ownership only when Desktop added it.
    fn triage_mark(&self, ctx: &StepContext<'_>) -> CallOutcome {
        let (Some(target), Some(w)) = (&self.triage, self.workflows.upgrade()) else {
            return CallOutcome::blocked("triage.no_issue");
        };
        if !self.allowed_all(
            ctx,
            &[
                (TRIAGE_ACTION, "Triage this issue?"),
                (LABEL_ACTION, "Mark this issue as being triaged?"),
            ],
        ) {
            return CallOutcome::blocked("governance.denied");
        }
        let workflow_id = self.workflow.as_ref().map(|wf| wf.workflow_id.as_str());
        match w.triage_marker_set(&target.project_id, &target.issue, ctx.run_id, workflow_id) {
            Ok(_) => CallOutcome::default(),
            Err(e) => {
                tracing::warn!(
                    code = e.stable_code().unwrap_or("unknown"),
                    "could not mark the issue as being triaged"
                );
                CallOutcome::failed("step.failed")
            }
        }
    }

    /// `triage.unmark`: removes `tamma:triaging` only when Desktop owns it for this run.
    fn triage_unmark(&self, ctx: &StepContext<'_>) -> CallOutcome {
        let Some(w) = self.workflows.upgrade() else {
            return CallOutcome::blocked("triage.no_issue");
        };
        match w.triage_marker_clear(ctx.run_id) {
            Ok(_) => CallOutcome::default(),
            Err(e) => {
                tracing::warn!(
                    code = e.stable_code().unwrap_or("unknown"),
                    "could not remove the triaging marker"
                );
                CallOutcome::failed("step.failed")
            }
        }
    }

    /// `labels.write`: adds the decided `tamma:` labels; never removes a label.
    fn triage_labels_write(&self, ctx: &StepContext<'_>) -> CallOutcome {
        let (Some(target), Some(w)) = (&self.triage, self.workflows.upgrade()) else {
            return CallOutcome::blocked("triage.no_issue");
        };
        if !self.allowed_all(
            ctx,
            &[
                (TRIAGE_ACTION, "Triage this issue?"),
                (
                    LABEL_ACTION,
                    "Label this issue with Tamma's triage decision?",
                ),
            ],
        ) {
            return CallOutcome::blocked("governance.denied");
        }
        let labels = decision_labels(&self.triage_state().decision);
        match w.triage_labels_write(&target.project_id, &target.issue, ctx.run_id, &labels) {
            Ok(()) => CallOutcome::default(),
            Err(e) => {
                tracing::warn!(
                    code = e.stable_code().unwrap_or("unknown"),
                    "could not label the triaged issue"
                );
                CallOutcome::failed("step.failed")
            }
        }
    }

    /// `split.create`: files the sub-issues `split.decompose` proposed, once per run.
    fn triage_split_create(&self, ctx: &StepContext<'_>) -> CallOutcome {
        let (Some(target), Some(w)) = (&self.triage, self.workflows.upgrade()) else {
            return CallOutcome::blocked("triage.no_issue");
        };
        let filed = |n: u32| CallOutcome {
            triage: Some(TriageReceipt {
                child_count: Some(n),
                ..Default::default()
            }),
            ..Default::default()
        };
        if let Some(n) = self.triage_state().filed {
            return filed(n);
        }
        // Filed before a restart: report it and file nothing new.
        if let Ok(Some(n)) = w.triage_split_filed(ctx.run_id) {
            self.triage_state().filed = Some(n);
            return filed(n);
        }
        if !self.allowed_all(
            ctx,
            &[
                (TRIAGE_ACTION, "Triage this issue?"),
                (CREATE_ACTION, "File the sub-issues triage proposed?"),
            ],
        ) {
            return CallOutcome::blocked("governance.denied");
        }
        let (children, round) = {
            let state = self.triage_state();
            (state.children.clone(), state.round)
        };
        if children.is_empty() {
            return needs_revision();
        }
        match w.triage_split_create(
            &target.project_id,
            &target.issue,
            ctx.run_id,
            round,
            &children,
        ) {
            Ok(n) => {
                self.triage_state().filed = Some(n);
                filed(n)
            }
            Err(e) => {
                tracing::warn!(
                    code = e.stable_code().unwrap_or("unknown"),
                    "could not file the sub-issues"
                );
                CallOutcome::failed("step.failed")
            }
        }
    }

    /// One read-only turn of a triage stage. A new draft replaces the old one, and a draft
    /// that fails or that a review does not approve is forgotten, so `labels.write` then
    /// writes `tamma:error` rather than a rejected decision.
    fn triage_turn(
        &self,
        ctx: &StepContext<'_>,
        role: Role,
        allowed_tools: &[String],
        max_turns: Option<u16>,
        delivery: &mut Delivery,
    ) -> CallOutcome {
        let stage = ctx.directive.stage_id.as_str();
        let draft = stage == "decision.draft";
        if draft {
            self.triage_state().drop_draft();
        }
        let outcome = self.triage_stage_turn(ctx, role, allowed_tools, max_turns, delivery);
        let rejected =
            outcome.status != CallStatus::Succeeded || outcome.review_approved == Some(false);
        if rejected && (draft || tamma_brain_client::triage::is_desktop_triage_review_stage(stage))
        {
            self.triage_state().drop_draft();
        }
        outcome
    }

    /// The triage size fork (#204) on a drafted decision: small / medium / large / split. The
    /// rule takes `split` when the draft proposed one and otherwise the draft's own size
    /// (`medium` when it named none). Hard cap: `split` is not allowed once this run filed
    /// sub-issues. Jev sees closed facts only (split proposed, needs a person, ambiguous); the
    /// issue's text, labels and the draft's size words never leave this computer. Returns the
    /// step only when Jev settled the fork, so the draft stays as the turn wrote it otherwise.
    fn triage_size_fork(
        &self,
        ctx: &StepContext<'_>,
        w: &tamma_workflows::Workflows,
        target: &TriageTarget,
        draft: &TriageReceipt,
        size: Option<&str>,
    ) -> Option<&'static str> {
        use tamma_workflows::decision::{
            ForkAsk, ForkFacts, WorkflowFork, CHOICE_LARGE, CHOICE_MEDIUM, CHOICE_SMALL,
        };
        let (split_proposed, needs_person, ambiguous, filed_here) = {
            let state = self.triage_state();
            (
                draft.split == Some(true),
                draft.automation.as_deref() == Some("needs-human"),
                state.decision.clarity.as_deref() == Some("ambiguous"),
                state.filed.is_some(),
            )
        };
        // Sub-issues this run filed before a restart count too: the split cap is on record.
        let filed = filed_here || matches!(w.triage_split_filed(ctx.run_id), Ok(Some(_)));
        let mut allowed = vec![CHOICE_SMALL, CHOICE_MEDIUM, CHOICE_LARGE];
        if !filed {
            allowed.push(CHOICE_SPLIT);
        }
        let rule = if split_proposed && !filed {
            CHOICE_SPLIT
        } else {
            match size.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
                Some("small") => CHOICE_SMALL,
                Some("large") => CHOICE_LARGE,
                _ => CHOICE_MEDIUM,
            }
        };
        let ask = ForkAsk::new(WorkflowFork::TriageSize, &allowed, rule)?.with_facts(ForkFacts {
            split_proposed: Some(split_proposed),
            needs_person: Some(needs_person),
            ambiguous: Some(ambiguous),
            ..ForkFacts::new(WorkflowFork::TriageSize)
        });
        let run_id = self
            .workflow
            .as_ref()
            .map_or(ctx.run_id, |wf| wf.workflow_id.as_str());
        // Each Brain-issued `decision.draft` step is its own fork: a retry of the same step
        // replays its stored step, and a restart never reuses another draft's.
        let key = format!(
            "triage:{}:triage_size:{}",
            ctx.run_id, ctx.directive.step_id
        );
        match w.workflow_fork(&target.project_id, run_id, &key, &ask) {
            Ok(step) if step.by_jev() => Some(step.choice),
            Ok(_) => None,
            Err(e) => {
                tracing::warn!(
                    code = e.stable_code().unwrap_or("unknown"),
                    "triage size fork fell back to the draft"
                );
                None
            }
        }
    }

    /// One read-only turn of a triage stage in the run's worktree, its answer mapped onto the
    /// closed triage vocabulary.
    fn triage_stage_turn(
        &self,
        ctx: &StepContext<'_>,
        role: Role,
        allowed_tools: &[String],
        max_turns: Option<u16>,
        delivery: &mut Delivery,
    ) -> CallOutcome {
        let (Some(target), Some(w)) = (&self.triage, self.workflows.upgrade()) else {
            return CallOutcome::blocked("triage.no_issue");
        };
        // Triage reads the project; it never edits it or runs commands.
        match TurnPermissions::for_call(role, allowed_tools) {
            Some(p) if !p.write && !p.shell => {}
            _ => return CallOutcome::blocked("provider_turn.invalid_tool_allowlist"),
        }
        // Every triage turn runs in the run's own checkout, never the person's.
        if !self.ensure_worktree(ctx) {
            return CallOutcome::blocked("provider_turn.no_workspace");
        }
        let stage = ctx.directive.stage_id.as_str();
        let mut extra = match w.triage_issue_input(&target.project_id, &target.issue) {
            Ok(text) => Zeroizing::new(text),
            Err(_) => return CallOutcome::blocked("inputs.missing"),
        };
        if let Some(ask) = stage_instructions(stage) {
            extra.push_str(&ask);
        }
        let mut outcome =
            self.provider_turn(ctx, role, allowed_tools, max_turns, delivery, Some(&extra));
        drop(extra);
        if outcome.status != CallStatus::Succeeded {
            return outcome;
        }
        let answer = outcome
            .artifacts
            .first()
            .and_then(|a| output_json(&a.bytes));
        let triage = answer.as_ref().and_then(triage_of);
        match stage {
            "ambiguity.score" => {
                let Some(clarity) = triage.and_then(|t| t.clarity) else {
                    return needs_revision();
                };
                self.triage_state().decision.clarity = Some(clarity.clone());
                outcome.triage = Some(TriageReceipt {
                    clarity: Some(clarity),
                    ..Default::default()
                });
            }
            "decision.draft" => {
                let Some(t) = triage.filter(|t| t.kind.is_some() && t.automation.is_some()) else {
                    return needs_revision();
                };
                let mut draft = TriageReceipt {
                    kind: t.kind,
                    priority: t.priority,
                    automation: t.automation,
                    split: t.split,
                    cause_unknown: t.cause_unknown,
                    ..Default::default()
                };
                let size = answer.as_ref().and_then(|a| a["size"].as_str());
                let fork = self.triage_size_fork(ctx, &w, target, &draft, size);
                if let Some(choice) = fork {
                    draft.split = Some(choice == CHOICE_SPLIT);
                }
                let mut state = self.triage_state();
                state.decision = TriageReceipt {
                    clarity: state.decision.clarity.take(),
                    ..draft.clone()
                };
                outcome.triage = Some(draft);
            }
            "split.decompose" => {
                let children = answer.as_ref().map(children_of).unwrap_or_default();
                if children.is_empty() {
                    return needs_revision();
                }
                let mut state = self.triage_state();
                // Sub-issues are filed once per run: a decomposition after they were filed
                // reports what was filed and files nothing new.
                let persisted = state
                    .filed
                    .or_else(|| w.triage_split_filed(ctx.run_id).ok().flatten());
                let count = match persisted {
                    Some(n) => n,
                    None => {
                        let count = children.len() as u32;
                        state.children = children;
                        state.round += 1;
                        count
                    }
                };
                outcome.triage = Some(TriageReceipt {
                    child_count: Some(count),
                    ..Default::default()
                });
            }
            _ => {}
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_turn_answer_is_read_in_the_closed_vocabulary_only() {
        let framed = b"Here you go:\n```json\n{\"kind\":\"tamma:backend-bug\",\"priority\":\"HIGH\",\"automation\":\"assist\",\"title\":\"CANARY\"}\n```";
        let t = triage_of(&output_json(framed).unwrap()).unwrap();
        assert_eq!(t.kind.as_deref(), Some("backend-bug"));
        assert_eq!(t.priority.as_deref(), Some("p1"));
        assert_eq!(t.automation.as_deref(), Some("assist"));
        assert!(output_json(b"no json at all").is_none());
        let nested = json!({"triage": {"clarity": "AMBIGUOUS", "reason": "CANARY"}});
        assert_eq!(
            triage_of(&nested).unwrap(),
            TriageReceipt {
                clarity: Some("ambiguous".into()),
                ..Default::default()
            }
        );
    }

    #[test]
    fn decision_labels_are_tamma_labels_or_the_error_label() {
        let d = TriageReceipt {
            kind: Some("feature".into()),
            priority: Some("p2".into()),
            automation: Some("auto".into()),
            split: Some(true),
            cause_unknown: Some(false),
            ..Default::default()
        };
        assert_eq!(
            decision_labels(&d),
            vec!["tamma:feature", "tamma:p2", "tamma:auto", "tamma:split"]
        );
        assert_eq!(
            decision_labels(&TriageReceipt::default()),
            vec![ERROR_LABEL]
        );
        let unknown = TriageReceipt {
            kind: Some("human-label".into()),
            automation: Some("auto".into()),
            ..Default::default()
        };
        assert_eq!(decision_labels(&unknown), vec![ERROR_LABEL]);
    }

    #[test]
    fn split_children_are_bounded_and_need_a_title() {
        let many: Vec<Value> = (0..20)
            .map(|i| json!({"title": format!("Part {i}"), "body": "x"}))
            .collect();
        assert_eq!(
            children_of(&json!({ "children": many })).len(),
            MAX_TRIAGE_CHILDREN
        );
        let untitled = json!({"children": [{"title": "  ", "body": "b"}, {"body": "c"}]});
        assert!(children_of(&untitled).is_empty());
    }
}
