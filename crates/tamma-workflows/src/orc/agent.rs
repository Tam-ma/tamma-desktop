//! The `agent` channel: requests from a project's sub-agents and threads to **that project's**
//! Tamma (design: `docs/design/ORCHESTRATOR-PER-PROJECT.md`, step 4).
//!
//! Every request is decided by the shared [`DecisionModule`] with the project's dial:
//!
//! * **help requests** (`orc.agent.request`, kind `help`) — a stuck agent's question, optionally
//!   with options. Options are reduced locally to abstract labels ([`HelpLabel`]); an option
//!   that commits to an action above the dial (or that only the user can choose) is removed
//!   before the module sees the set. Within the dial the project's Tamma picks an option on the
//!   user's behalf; otherwise the question goes to **Needs you** in that project (a Task View
//!   item answered only through `task.respond`). A real text reply, when one is needed, is
//!   written by the project's chat model *after* the choice is committed.
//! * **tool approvals** — decided where they always were (the provider turn, through the same
//!   module), then recorded here by [`AgentChannelBridge`] with the requesting agent's role and
//!   provider/model. Their outcomes and human prompt are unchanged.
//! * **plan / review / merge decisions** — `route_acceptance` and workflow action gates record
//!   their requests and routing here (`decision.request` / `decision.route`).
//!
//! Rows are per project (`orc_messages.project_id`); a request is always routed by the project
//! of the requesting agent's workflow, never by a caller-supplied project.

use std::collections::BTreeSet;
use std::sync::{mpsc, Arc, Mutex, Weak};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::decision::{
    action_entry_from_catalog, emit_decision_audit, AbstractContext, ActionCategory, ActionEntry,
    ActionRef, AuditEvent, ChoiceId, ChoiceOption, ChoiceSet, DeciderKind, DecisionCounts,
    DecisionKind, DecisionModule, DecisionOutcome, DecisionReason, DecisionRequest, LocalContext,
    ReasonCode, ALWAYS_HUMAN,
};
use crate::docs::parse;
use crate::error::{Result, WorkflowError};
use crate::governance::{shipped_catalog, Decision as GovernanceDecision};
use crate::ports::ChatRequest;
use crate::service::{new_id, stable_id, Workflows};
use crate::tasks::{create_task, open_bookmark, Gate, NewTask};

/// The channel name in `orc_messages`.
pub const CHANNEL: &str = "agent";
/// Bookmark gate / Task View kind of an escalated help request.
pub const HELP_GATE: &str = "help";
/// Most options one help request may offer.
pub const MAX_HELP_OPTIONS: usize = 8;
const MAX_QUESTION_CHARS: usize = 4_000;
const MAX_OPTION_CHARS: usize = 500;
const MAX_REPLY_CHARS: usize = 4_000;

/// Abstract label of one help option: the only thing the decision module (and any remote
/// reasoner) learns about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HelpLabel {
    Proceed,
    Skip,
    UseDefault,
    ChangeScope,
    Other,
}

impl HelpLabel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proceed => "proceed",
            Self::Skip => "skip",
            Self::UseDefault => "use_default",
            Self::ChangeScope => "change_scope",
            Self::Other => "other",
        }
    }

    /// Tighten-only rank: higher is more restrictive.
    const fn restrictiveness(self) -> u8 {
        match self {
            Self::Proceed => 0,
            Self::UseDefault => 1,
            Self::Skip => 2,
            Self::ChangeScope => 3,
            Self::Other => 4,
        }
    }

    /// Which label Tamma prefers when several are legal (lower first).
    const fn preference(self) -> u8 {
        match self {
            Self::UseDefault => 0,
            Self::Proceed => 1,
            Self::Skip => 2,
            Self::ChangeScope => 3,
            Self::Other => 4,
        }
    }

    /// Changing scope or a free-form choice needs the user's intent: never automated.
    const fn needs_user(self) -> bool {
        matches!(self, Self::ChangeScope | Self::Other)
    }

    /// Local reduction of an agent's option text to an abstract label.
    pub fn reduce(text: &str) -> Self {
        let t = text.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
        if has(&[
            "scope",
            "instead",
            "different approach",
            "rewrite",
            "redesign",
        ]) {
            Self::ChangeScope
        } else if has(&["default", "recommended", "standard", "existing"]) {
            Self::UseDefault
        } else if has(&[
            "skip", "leave it", "ignore", "not now", "later", "don't", "do not",
        ]) {
            Self::Skip
        } else if has(&[
            "proceed",
            "continue",
            "go ahead",
            "yes",
            "keep going",
            "do it",
        ]) {
            Self::Proceed
        } else {
            Self::Other
        }
    }
}

/// One option a stuck agent offers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelpOptionIn {
    /// The agent's own wording (local only; never sent to the decision module).
    pub text: String,
    /// The agent's abstract label; reduced locally from `text` when absent.
    #[serde(default)]
    pub label: Option<HelpLabel>,
    /// The Action Catalog key this option commits to, when it commits to one.
    #[serde(default)]
    pub action_key: Option<String>,
    #[serde(default)]
    pub recommended: bool,
}

/// `orc.agent.request` params.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentRequestParams {
    /// `help` (tool approvals arrive from provider turns; plan/review/merge from workflows).
    kind: String,
    /// The agent's idempotency key for this request.
    request_id: String,
    /// The requesting agent's workflow run (sets the audit `run_id` and the project).
    workflow_id: String,
    /// Optional cross-check: must equal the workflow's project.
    #[serde(default)]
    project_id: Option<String>,
    /// The requesting agent's role (`developer`, `reviewer`, …).
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    provider_instance_id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    turn_id: Option<String>,
    question: String,
    #[serde(default)]
    options: Vec<HelpOptionIn>,
    /// The action the agent is performing (its level bounds options that name no action).
    #[serde(default)]
    action_key: Option<String>,
    /// The agent says only the user can answer (their intent is needed).
    #[serde(default)]
    needs_user_intent: bool,
    /// Ask for a written reply even when an option is picked.
    #[serde(default)]
    wants_reply: bool,
}

/// `orc.agent.reply` params.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentReplyParams {
    request_id: String,
    workflow_id: String,
}

/// One option after local reduction and dial filtering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedOption {
    /// `option_{n}` (1-based, numbered before filtering so the mapping stays stable).
    pub choice: String,
    pub text: String,
    pub label: HelpLabel,
    pub level: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_key: Option<String>,
    pub recommended: bool,
    /// Whether the option was offered to the decision module (false: above the dial or
    /// only the user can choose it).
    pub kept: bool,
}

/// A help request reduced to a [`DecisionRequest`].
#[derive(Debug, Clone)]
pub struct HelpPlan {
    pub request: DecisionRequest,
    pub options: Vec<PlannedOption>,
    /// The agent offered no options: the single synthetic option means "Tamma answers".
    pub open_question: bool,
}

/// Resolved policy for one action key (level and whether policy lets it run automatically).
#[derive(Debug, Clone, Copy)]
pub struct ActionLevel {
    pub level: u8,
    pub automated_by_policy: bool,
}

/// Builds the governed decision for a help request. Pure: `level_of` resolves catalog keys
/// against the current policy and dial.
pub fn plan_help(
    project_id: &str,
    run_id: &str,
    base: (
        ActionEntry,
        ActionCategory,
        BTreeSet<crate::decision::ActionTrait>,
    ),
    dial: u8,
    options: &[HelpOptionIn],
    needs_user_intent: bool,
    level_of: &dyn Fn(&str) -> ActionLevel,
) -> HelpPlan {
    let (mut entry, category, traits) = base;
    let base_level = entry.level.unwrap_or(ALWAYS_HUMAN);
    let open_question = options.is_empty();
    let synthetic = [HelpOptionIn {
        text: "Answer from what is known about the project".into(),
        label: Some(HelpLabel::Proceed),
        action_key: None,
        recommended: true,
    }];
    let source: &[HelpOptionIn] = if open_question { &synthetic } else { options };
    let planned: Vec<PlannedOption> = source
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let label = o.label.unwrap_or_else(|| HelpLabel::reduce(&o.text));
            let level = if label.needs_user() {
                ALWAYS_HUMAN
            } else if let Some(key) = &o.action_key {
                let resolved = level_of(key);
                if resolved.automated_by_policy {
                    resolved.level.max(base_level)
                } else {
                    ALWAYS_HUMAN
                }
            } else {
                base_level
            };
            PlannedOption {
                choice: format!("option_{}", i + 1),
                text: o.text.clone(),
                label,
                level,
                action_key: o.action_key.clone(),
                recommended: o.recommended,
                kept: level < ALWAYS_HUMAN && level <= dial,
            }
        })
        .collect();
    let kept: Vec<&PlannedOption> = planned.iter().filter(|o| o.kept).collect();
    let choice_options = kept
        .iter()
        .map(|o| {
            ChoiceOption::new(
                ChoiceId::new(&o.choice),
                o.label.as_str(),
                o.label.restrictiveness(),
            )
            .with_required_level(o.level)
        })
        .collect();
    let baseline = kept
        .iter()
        .min_by_key(|o| (!o.recommended, o.label.preference(), o.choice.clone()))
        .map(|o| ChoiceId::new(&o.choice));
    if needs_user_intent {
        entry = entry.with_force_human(
            true,
            Some(DecisionReason::new(ReasonCode::HelpRequiresHuman)),
        );
    }
    let mut abstract_view = AbstractContext::new(&entry.action_id, category, base_level);
    abstract_view.traits = traits;
    abstract_view.counts = DecisionCounts {
        actions: u16::try_from(planned.len()).unwrap_or(u16::MAX),
        ..Default::default()
    };
    HelpPlan {
        request: DecisionRequest {
            project_id: project_id.to_owned(),
            run_id: run_id.to_owned(),
            kind: DecisionKind::HelpRequest,
            action: ActionRef::from_entry(entry),
            concrete: LocalContext {
                baseline_choice: baseline,
                baseline_reason: Some(DecisionReason::within_dial(dial)),
                ..Default::default()
            },
            abstract_view,
            choices: ChoiceSet::help_request(choice_options),
        },
        options: planned,
        open_question,
    }
}

/// One `agent` channel row.
pub(crate) struct AgentMessage<'a> {
    pub project_id: &'a str,
    pub direction: &'a str,
    pub kind: &'a str,
    pub body: Value,
    pub principal: Option<&'a str>,
    pub work_id: Option<&'a str>,
    pub dedupe_key: Option<&'a str>,
    pub correlation_id: Option<&'a str>,
    pub causation_id: Option<&'a str>,
}

/// Appends an `agent` channel row; a repeated `dedupe_key` is ignored (returns `None`).
pub(crate) fn record(conn: &Connection, m: &AgentMessage<'_>, now: &str) -> Result<Option<String>> {
    let id = new_id();
    let n = conn.execute(
        "INSERT OR IGNORE INTO orc_messages (message_id, channel, direction, project_id, kind, body,
            principal, work_id, dedupe_key, correlation_id, causation_id, state, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'recorded', ?12)",
        params![
            id,
            CHANNEL,
            m.direction,
            m.project_id,
            m.kind,
            serde_json::to_string(&m.body)?,
            m.principal,
            m.work_id,
            m.dedupe_key,
            m.correlation_id,
            m.causation_id,
            now
        ],
    )?;
    Ok((n == 1).then_some(id))
}

/// The project of a workflow run, if the run exists.
pub(crate) fn workflow_project(conn: &Connection, workflow_id: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT project_id FROM workflows WHERE workflow_id = ?1",
            [workflow_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .filter(|s| !s.is_empty()))
}

fn bounded(field: &str, text: &str, max: usize) -> Result<String> {
    let t = text.trim();
    if t.is_empty() {
        return Err(WorkflowError::invalid(format!(
            "`{field}` must not be empty"
        )));
    }
    if t.chars().count() > max {
        return Err(WorkflowError::invalid(format!(
            "`{field}` must be at most {max} characters"
        )));
    }
    Ok(t.to_owned())
}

fn clip(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// Fetches the latest committed state of a help request (answer, or where it was routed).
fn reply_state(conn: &Connection, project_id: &str, request_id: &str) -> Result<Option<Value>> {
    let row = |kind: &str| -> Result<Option<Value>> {
        let body: Option<String> = conn
            .query_row(
                "SELECT body FROM orc_messages WHERE project_id = ?1 AND channel = 'agent'
                 AND correlation_id = ?2 AND kind = ?3 ORDER BY seq DESC LIMIT 1",
                params![project_id, request_id, kind],
                |r| r.get(0),
            )
            .optional()?;
        Ok(body.and_then(|b| serde_json::from_str(&b).ok()))
    };
    if let Some(answer) = row("help.answer")? {
        return Ok(Some(json!({"state": "answered", "answer": answer})));
    }
    if let Some(route) = row("help.route")? {
        let state = if route["decision"] == "route_human" {
            "needs_you"
        } else {
            "deciding"
        };
        return Ok(Some(json!({"state": state, "route": route})));
    }
    Ok(None)
}

impl Workflows {
    /// The project of `workflow_id`, if the run exists (provider turns started without one).
    pub fn project_of_workflow(&self, workflow_id: &str) -> Option<String> {
        self.read(|c| workflow_project(c, workflow_id))
            .ok()
            .flatten()
    }

    /// `orc.agent.request`: a sub-agent asks its project's Tamma for help.
    pub fn orc_agent_request(&self, raw: Value, principal: &str) -> Result<Value> {
        let p: AgentRequestParams = parse(raw)?;
        if p.kind != "help" {
            return Err(WorkflowError::invalid(
                "kind must be `help` (tool approvals and plan/review/merge decisions are routed by the daemon)",
            ));
        }
        stable_id("request_id", &p.request_id)?;
        stable_id("workflow_id", &p.workflow_id)?;
        let question = bounded("question", &p.question, MAX_QUESTION_CHARS)?;
        if p.options.len() > MAX_HELP_OPTIONS {
            return Err(WorkflowError::invalid(format!(
                "at most {MAX_HELP_OPTIONS} options"
            )));
        }
        let mut options = p.options.clone();
        for o in &mut options {
            o.text = bounded("options[].text", &o.text, MAX_OPTION_CHARS)?;
        }
        let now = self.now();
        let routed = self.tx(|tx| {
            let wf = crate::engine::load_workflow(tx, &p.workflow_id)?;
            let project_id = if wf.project_id.is_empty() {
                crate::orc::DEFAULT_PROJECT.to_owned()
            } else {
                wf.project_id.clone()
            };
            if p.project_id.as_deref().is_some_and(|claimed| claimed != project_id) {
                return Err(WorkflowError::invalid(
                    "project_id does not match the requesting agent's workflow",
                ));
            }
            // Idempotent per request: a retry returns what was committed (a committed choice is
            // replayed, never re-decided).
            if let Some(state) = reply_state(tx, &project_id, &p.request_id)? {
                return Ok(Err((project_id, state)));
            }
            if !matches!(wf.status.as_str(), "running" | "waiting") {
                return Err(WorkflowError::conflict("This run is no longer active."));
            }
            let orc = crate::orc::ensure_orc(tx, &project_id, &now)?;
            let catalog = shipped_catalog();
            let policy = crate::policy::load_policy(tx)?;
            let action_key = p.action_key.clone().unwrap_or_else(|| "agent-action:unknown".into());
            let base_resolved = crate::policy::decide(tx, &action_key)?;
            let dial = base_resolved.dial;
            let base = action_entry_from_catalog(catalog, &policy, &action_key, dial);
            let level_of = |key: &str| -> ActionLevel {
                match crate::policy::decide(tx, key) {
                    Ok(r) if catalog.get(key).is_some() => ActionLevel {
                        level: r.min_autonomy,
                        automated_by_policy: r.decision == GovernanceDecision::Automated
                            || (r.decision == GovernanceDecision::Human && r.min_autonomy > r.dial),
                    },
                    _ => ActionLevel {
                        level: ALWAYS_HUMAN,
                        automated_by_policy: false,
                    },
                }
            };
            let plan = plan_help(
                &project_id,
                &p.workflow_id,
                base,
                dial,
                &options,
                p.needs_user_intent,
                &level_of,
            );
            let inbound = record(
                tx,
                &AgentMessage {
                    project_id: &project_id,
                    direction: "inbound",
                    kind: "help.request",
                    body: json!({
                        "request_id": p.request_id,
                        "question": question,
                        "options": plan.options,
                        "action_key": action_key,
                        "needs_user_intent": p.needs_user_intent,
                        "open_question": plan.open_question,
                        "role": p.role,
                        "provider_instance_id": p.provider_instance_id,
                        "model": p.model,
                        "thread_id": p.thread_id,
                        "turn_id": p.turn_id,
                    }),
                    principal: Some(principal),
                    work_id: Some(&p.workflow_id),
                    dedupe_key: Some(&p.request_id),
                    correlation_id: Some(&p.request_id),
                    causation_id: None,
                },
                &now,
            )?
            .ok_or_else(|| WorkflowError::conflict("this help request was already recorded"))?;
            let (decision, audit) = DecisionModule::with_rules(dial).decide_with_audit(&plan.request);
            emit_decision_audit(tx, &audit)?;
            let tamma = crate::orc::principal(&project_id, &orc);
            if decision.is_proceed() {
                let choice = decision.choice.clone().ok_or_else(|| {
                    WorkflowError::internal("an automated help decision carried no choice")
                })?;
                let picked = plan
                    .options
                    .iter()
                    .find(|o| o.choice == choice.as_str())
                    .cloned()
                    .ok_or_else(|| WorkflowError::internal("decided option vanished"))?;
                record(
                    tx,
                    &AgentMessage {
                        project_id: &project_id,
                        direction: "outbound",
                        kind: "help.route",
                        body: json!({
                            "request_id": p.request_id,
                            "decision": "tamma_answers",
                            "choice": choice,
                            "audit_id": audit.audit_id,
                            "dial": dial,
                            "level": decision.level,
                            "by": tamma,
                        }),
                        principal: Some(&tamma),
                        work_id: Some(&p.workflow_id),
                        dedupe_key: None,
                        correlation_id: Some(&p.request_id),
                        causation_id: Some(&inbound),
                    },
                    &now,
                )?;
                return Ok(Ok(TammaAnswer {
                    project_id,
                    tamma,
                    inbound,
                    picked,
                    open_question: plan.open_question,
                    question,
                    options: plan.options,
                    audit_id: audit.audit_id,
                }));
            }
            // Needs you, in this project only.
            let rev = "1";
            let gate = Gate {
                workflow_id: &p.workflow_id,
                generation: wf.generation,
                gate: HELP_GATE,
                subject_id: &p.request_id,
                subject_revision: rev,
                attempt: 1,
            };
            let (bm, _) = open_bookmark(
                tx,
                &gate,
                &json!({"request_id": p.request_id, "project_id": project_id, "inbound_message_id": inbound}),
                "agent-help/v1",
                &now,
            )?;
            let who = p
                .role
                .as_deref()
                .filter(|r| !r.trim().is_empty())
                .map_or_else(|| "An agent".to_owned(), |r| format!("The {} agent", r.trim()));
            let task = create_task(
                tx,
                &bm.bookmark_id,
                &NewTask {
                    kind: HELP_GATE,
                    workflow_id: p.workflow_id.clone(),
                    issue_id: wf.issue_id.clone(),
                    project_id: project_id.clone(),
                    title: format!("{who} needs your help"),
                    summary: clip(&question, 500),
                    subject: json!({
                        "kind": "help",
                        "id": p.request_id,
                        "question": question,
                        "options": plan.options.iter().map(|o| json!({
                            "id": o.choice,
                            "label": o.text,
                            "recommended": o.recommended,
                        })).collect::<Vec<_>>(),
                        "role": p.role,
                        "level": decision.level,
                        "dial": dial,
                    }),
                    action_key: action_key.clone(),
                    reason: needs_you_reason(decision.reason.code()).to_owned(),
                    always_escalate: decision.level >= ALWAYS_HUMAN,
                },
                &now,
            )?;
            record(
                tx,
                &AgentMessage {
                    project_id: &project_id,
                    direction: "outbound",
                    kind: "help.route",
                    body: json!({
                        "request_id": p.request_id,
                        "decision": "route_human",
                        "task_id": task.task_id,
                        "reason_code": decision.reason.code(),
                        "audit_id": audit.audit_id,
                        "dial": dial,
                        "level": decision.level,
                    }),
                    principal: Some(&tamma),
                    work_id: Some(&p.workflow_id),
                    dedupe_key: None,
                    correlation_id: Some(&p.request_id),
                    causation_id: Some(&inbound),
                },
                &now,
            )?;
            Ok(Err((
                project_id.clone(),
                json!({
                    "state": "needs_you",
                    "task_id": task.task_id,
                    "reason_code": decision.reason.code(),
                }),
            )))
        })?;
        match routed {
            Err((project_id, state)) => self.finish_replayed(&p, project_id, state),
            Ok(routed) => self.write_help_answer(&p, routed),
        }
    }

    /// A retried request whose choice was committed but whose answer was not yet written:
    /// write it now from the committed choice.
    fn finish_replayed(
        &self,
        p: &AgentRequestParams,
        project_id: String,
        state: Value,
    ) -> Result<Value> {
        if state["state"] != "deciding" {
            let mut out = state;
            out["request_id"] = json!(p.request_id);
            out["project_id"] = json!(project_id);
            return Ok(out);
        }
        let route = &state["route"];
        let committed = self.read(|c| {
            let row: Option<(String, String)> = c
                .query_row(
                    "SELECT message_id, body FROM orc_messages WHERE project_id = ?1 AND channel = 'agent'
                     AND correlation_id = ?2 AND kind = 'help.request' LIMIT 1",
                    params![project_id, p.request_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            Ok(row)
        })?;
        let Some((inbound, body)) = committed else {
            return Err(WorkflowError::internal("help request vanished"));
        };
        let body: Value = serde_json::from_str(&body)?;
        let options: Vec<PlannedOption> = serde_json::from_value(body["options"].clone())?;
        let picked = options
            .iter()
            .find(|o| Some(o.choice.as_str()) == route["choice"].as_str())
            .cloned()
            .ok_or_else(|| WorkflowError::internal("committed option vanished"))?;
        let open_question = body["open_question"].as_bool().unwrap_or(false);
        self.write_help_answer(
            p,
            TammaAnswer {
                project_id,
                tamma: route["by"].as_str().unwrap_or_default().to_owned(),
                inbound,
                picked,
                open_question,
                question: body["question"].as_str().unwrap_or_default().to_owned(),
                options,
                audit_id: route["audit_id"].as_str().unwrap_or_default().to_owned(),
            },
        )
    }

    /// After a committed automated choice: writes the reply (the project's chat model when real
    /// text is needed, else a fixed template) and records `help.answer`.
    fn write_help_answer(&self, p: &AgentRequestParams, routed: TammaAnswer) -> Result<Value> {
        let TammaAnswer {
            project_id,
            tamma,
            inbound,
            picked,
            open_question,
            question,
            options,
            audit_id,
        } = routed;
        let needs_text = open_question || p.wants_reply;
        let (reply, writer) = if needs_text {
            let listed: Vec<String> = options
                .iter()
                .filter(|_| !open_question)
                .map(|o| format!("{}. {}", o.choice.trim_start_matches("option_"), o.text))
                .collect();
            let prompt = format!(
                "An agent working on this project ({role}) is stuck and asked:\n{question}\n\n{offered}\
                 The decision is already made and must not change: {decided}.\n\
                 Write a short, direct reply to the agent (at most 4 sentences) that carries out that decision. \
                 Plain text only. Do not use tools and do not offer other options.",
                role = p.role.as_deref().unwrap_or("unknown role"),
                offered = if listed.is_empty() {
                    String::new()
                } else {
                    format!("Options it offered:\n{}\n\n", listed.join("\n"))
                },
                decided = if open_question {
                    "answer it from what is known about the project; if unsure, tell it to take the safest default".to_owned()
                } else {
                    format!("go with option {} ({})", picked.choice.trim_start_matches("option_"), picked.text)
                },
            );
            let req = ChatRequest {
                approval_policy: tamma_providers::approvals::ReadPolicy::default(),
                cwd: None,
                message_id: new_id(),
                project_id: project_id.clone(),
                prompt,
                text: question.clone(),
                allowed_tools: Some(Vec::new()),
                workflow_id: Some(format!("orc-help-{}", p.request_id)),
            };
            match self.cfg.ports.chat.reply(&req) {
                Ok(r) if !r.text.trim().is_empty() => {
                    (clip(r.text.trim(), MAX_REPLY_CHARS), "model")
                }
                _ => (template_reply(&picked, open_question), "template"),
            }
        } else {
            (template_reply(&picked, open_question), "template")
        };
        let answer = json!({
            "request_id": p.request_id,
            "choice": picked.choice,
            "option": if open_question { Value::Null } else { json!(picked.text) },
            "label": picked.label,
            "reply": reply,
            "writer": writer,
            "by": tamma,
            "decider": DeciderKind::Rules,
            "audit_id": audit_id,
        });
        let now = self.now();
        self.tx(|tx| {
            record(
                tx,
                &AgentMessage {
                    project_id: &project_id,
                    direction: "outbound",
                    kind: "help.answer",
                    body: answer.clone(),
                    principal: Some(&tamma),
                    work_id: Some(&p.workflow_id),
                    dedupe_key: Some(&format!("{}:answer", p.request_id)),
                    correlation_id: Some(&p.request_id),
                    causation_id: Some(&inbound),
                },
                &now,
            )?;
            Ok(())
        })?;
        let committed = self
            .read(|c| reply_state(c, &project_id, &p.request_id))?
            .unwrap_or_else(|| json!({"state": "answered", "answer": answer}));
        let mut out = committed;
        out["request_id"] = json!(p.request_id);
        out["project_id"] = json!(project_id);
        Ok(out)
    }

    /// `orc.agent.reply`: the current answer to a help request, read in the requesting
    /// workflow's project only.
    pub fn orc_agent_reply(&self, raw: Value) -> Result<Value> {
        let p: AgentReplyParams = parse(raw)?;
        stable_id("request_id", &p.request_id)?;
        stable_id("workflow_id", &p.workflow_id)?;
        self.read(|c| {
            let project_id = workflow_project(c, &p.workflow_id)?.ok_or_else(|| {
                WorkflowError::not_found(format!("workflow {} not found", p.workflow_id))
            })?;
            let mut out = reply_state(c, &project_id, &p.request_id)?.ok_or_else(|| {
                WorkflowError::not_found("no help request with that request_id in this project")
            })?;
            out["request_id"] = json!(p.request_id);
            out["project_id"] = json!(project_id);
            Ok(out)
        })
    }

    /// Records one governed tool-approval decision in the requesting project's agent channel
    /// (with the requesting agent's role and provider/model). Idempotent per audit id.
    pub fn record_tool_approval(
        &self,
        rec: &tamma_providers::turns::AgentToolApproval,
    ) -> Result<()> {
        let selection = self
            .cfg
            .ports
            .hub
            .as_ref()
            .and_then(|hub| hub.active_attempt(&rec.workflow_id));
        let now = self.now();
        self.tx(|tx| {
            let project_id = Some(rec.project_id.clone())
                .filter(|p| !p.is_empty())
                .or(workflow_project(tx, &rec.workflow_id)?)
                .unwrap_or_else(|| crate::orc::DEFAULT_PROJECT.to_owned());
            let orc = crate::orc::ensure_orc(tx, &project_id, &now)?;
            let a = &rec.audit;
            let by_user = a.decider == DeciderKind::User;
            let kind = if by_user {
                "tool_approval.answered"
            } else if a.reason.code() == ReasonCode::ReadOnlySummary {
                "tool_approval.summary"
            } else {
                "tool_approval"
            };
            let tamma = crate::orc::principal(&project_id, &orc);
            record(
                tx,
                &AgentMessage {
                    project_id: &project_id,
                    direction: "inbound",
                    kind,
                    body: json!({
                        "request_id": rec.request_id,
                        "turn_id": rec.turn_id,
                        "thread_id": rec.sub_thread_id,
                        "role": rec.role,
                        "provider_instance_id": selection.as_ref().map(|s| &s.instance_id),
                        "model": selection.as_ref().map(|s| &s.model),
                        "action_id": a.action_id,
                        "action_label": a.action_label,
                        "level": a.level,
                        "dial": a.dial,
                        "outcome": a.outcome,
                        "choice": a.choice,
                        "decider": a.decider,
                        "reason_code": a.reason.code(),
                        "count": a.count,
                        "audit_id": a.audit_id,
                        "decided_by": if by_user { "user".to_owned() } else if a.outcome == DecisionOutcome::Escalate { "needs_you".to_owned() } else { tamma.clone() },
                    }),
                    principal: None,
                    work_id: Some(&rec.workflow_id),
                    dedupe_key: Some(&a.audit_id),
                    correlation_id: rec.request_id.as_deref(),
                    causation_id: Some(&rec.turn_id),
                },
                &now,
            )?;
            Ok(())
        })
    }

    /// Records a Needs-you answer to a help request (`task.respond` on a `help` task).
    pub(crate) fn record_help_human_answer(
        tx: &Connection,
        task: &crate::tasks::TaskItem,
        response: crate::tasks::TaskResponse,
        choice: Option<&str>,
        feedback: Option<&str>,
        principal: &str,
        now: &str,
    ) -> Result<()> {
        use crate::tasks::TaskResponse as R;
        let request_id = task.subject["id"].as_str().unwrap_or_default();
        let option_text = choice.and_then(|c| {
            task.subject["options"]
                .as_array()?
                .iter()
                .find(|o| o["id"] == c)?["label"]
                .as_str()
                .map(str::to_owned)
        });
        let (choice_id, outcome, reply) = match response {
            R::Accept => {
                let c = choice.unwrap_or_default();
                (
                    ChoiceId::new(c),
                    DecisionOutcome::Proceed,
                    match (&option_text, feedback.filter(|f| !f.trim().is_empty())) {
                        (Some(t), Some(f)) => format!("Go with: {t}. {f}"),
                        (Some(t), None) => format!("Go with: {t}."),
                        (None, _) => feedback.unwrap_or_default().to_owned(),
                    },
                )
            }
            R::RequestRevision => (
                ChoiceId::request_revision(),
                DecisionOutcome::Proceed,
                feedback.unwrap_or_default().trim().to_owned(),
            ),
            R::Reject | R::Escalate | R::Retry => (
                ChoiceId::reject(),
                DecisionOutcome::Refuse,
                "Stop here; the user declined.".to_owned(),
            ),
        };
        let level = u8::try_from(
            task.subject["level"]
                .as_u64()
                .unwrap_or(u64::from(ALWAYS_HUMAN)),
        )
        .unwrap_or(ALWAYS_HUMAN);
        let dial = u8::try_from(task.subject["dial"].as_u64().unwrap_or(0)).unwrap_or(0);
        let label = shipped_catalog()
            .get(&task.action_key)
            .map_or("Answer an agent's question", |d| d.description.as_str());
        let audit = AuditEvent::human_resolution(
            &task.project_id,
            &task.workflow_id,
            DecisionKind::HelpRequest,
            &task.action_key,
            label,
            level,
            dial,
            outcome,
            choice_id.clone(),
        );
        emit_decision_audit(tx, &audit)?;
        record(
            tx,
            &AgentMessage {
                project_id: &task.project_id,
                direction: "outbound",
                kind: "help.answer",
                body: json!({
                    "request_id": request_id,
                    "choice": choice_id,
                    "option": option_text,
                    "reply": clip(&reply, MAX_REPLY_CHARS),
                    "writer": "user",
                    "by": principal,
                    "decider": DeciderKind::User,
                    "task_id": task.task_id,
                    "audit_id": audit.audit_id,
                }),
                principal: Some(principal),
                work_id: Some(&task.workflow_id),
                dedupe_key: Some(&format!("{request_id}:answer")),
                correlation_id: Some(request_id),
                causation_id: Some(&task.task_id),
            },
            now,
        )?;
        Ok(())
    }
}

/// Routes one workflow action gate (push, pull request, merge, implementation start) through
/// the shared module for the workflow's project and records it in the agent channel. The
/// outcome equals the policy read the caller already acts on; this adds the governed audit and
/// the channel record, once per gate identity (`gate_key`).
pub(crate) fn route_action_gate(
    tx: &Connection,
    wf: &crate::engine::WorkflowRow,
    stage_id: &str,
    action_key: &str,
    resolved: &crate::governance::ResolvedThreshold,
    gate_key: &str,
    now: &str,
) -> Result<()> {
    let project_id = if wf.project_id.is_empty() {
        crate::orc::DEFAULT_PROJECT
    } else {
        wf.project_id.as_str()
    };
    let merge = action_key == "effect:forge.pr.merge";
    let kind = if merge {
        DecisionKind::ReviewAcceptance
    } else {
        DecisionKind::ToolApproval
    };
    let policy = crate::policy::load_policy(tx)?;
    let (entry, category, traits) =
        action_entry_from_catalog(shipped_catalog(), &policy, action_key, resolved.dial);
    let level = entry.level.unwrap_or(ALWAYS_HUMAN);
    let mut abstract_view = AbstractContext::new(&entry.action_id, category, level);
    abstract_view.traits = traits;
    abstract_view.stage = Some(tamma_decide::StageKind::classify(stage_id));
    let baseline = if merge {
        ChoiceId::accept()
    } else {
        ChoiceId::allow_once()
    };
    let req = DecisionRequest {
        project_id: project_id.to_owned(),
        run_id: wf.workflow_id.clone(),
        kind,
        action: ActionRef::from_entry(entry),
        concrete: LocalContext {
            subject_id: Some(stage_id.to_owned()),
            baseline_choice: Some(baseline),
            baseline_reason: Some(DecisionReason::within_dial(resolved.dial)),
            ..Default::default()
        },
        abstract_view,
        choices: ChoiceSet::for_kind(kind),
    };
    let (decision, audit) = DecisionModule::with_rules(resolved.dial).decide_with_audit(&req);
    let orc = crate::orc::ensure_orc(tx, project_id, now)?;
    let tamma = crate::orc::principal(project_id, &orc);
    let automated = decision.is_proceed();
    let recorded = record(
        tx,
        &AgentMessage {
            project_id,
            direction: "outbound",
            kind: "decision.route",
            body: json!({
                "subject": if merge { "merge" } else { "action" },
                "stage_id": stage_id,
                "action_key": action_key,
                "decision": if automated { "self_approve" } else { "route_human" },
                "decisionKind": kind,
                "auditId": audit.audit_id,
                "threshold": resolved.min_autonomy,
                "dial": resolved.dial,
                "by": if automated { tamma.as_str() } else { "needs_you" },
            }),
            principal: Some(&tamma),
            work_id: Some(&wf.workflow_id),
            dedupe_key: Some(gate_key),
            correlation_id: Some(&wf.workflow_id),
            causation_id: Some(gate_key),
        },
        now,
    )?;
    if recorded.is_some() {
        emit_decision_audit(tx, &audit)?;
    }
    Ok(())
}

/// Plain-English reason shown on a Needs-you help item.
fn needs_you_reason(code: ReasonCode) -> &'static str {
    match code {
        ReasonCode::HelpRequiresHuman => "The agent needs to know what you want.",
        ReasonCode::NoLegalChoice => "Only you can choose between these options.",
        ReasonCode::AlwaysHuman | ReasonCode::PolicyHumanRequired => {
            "You always answer this kind of question."
        }
        ReasonCode::UnknownAction => {
            "Tamma does not know this kind of request, so it is asking you."
        }
        _ => "This needs your answer at your current automation level.",
    }
}

/// Deterministic reply for a pure choice (no model call).
fn template_reply(picked: &PlannedOption, open_question: bool) -> String {
    if open_question {
        "Take the safest default that stays within the task, and note the assumption in your report.".into()
    } else {
        format!("Go with: {}.", picked.text)
    }
}

/// A help request the project's Tamma answers (committed; the reply is written next).
struct TammaAnswer {
    project_id: String,
    tamma: String,
    inbound: String,
    picked: PlannedOption,
    open_question: bool,
    question: String,
    options: Vec<PlannedOption>,
    audit_id: String,
}

/// Connects live provider turns to each project's Tamma: records every governed tool-approval
/// decision in the requesting project's `agent` channel. Writes happen on a dedicated worker
/// so the provider's approval path never waits on the workflow database.
pub struct AgentChannelBridge {
    wf: Weak<Workflows>,
    queue: Mutex<mpsc::Sender<tamma_providers::turns::AgentToolApproval>>,
}

impl std::fmt::Debug for AgentChannelBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentChannelBridge").finish_non_exhaustive()
    }
}

impl AgentChannelBridge {
    /// Starts the recording worker; it ends when the bridge is dropped.
    pub fn start(wf: &Arc<Workflows>) -> Arc<Self> {
        let (send, recv) = mpsc::channel::<tamma_providers::turns::AgentToolApproval>();
        let weak = Arc::downgrade(wf);
        let worker = weak.clone();
        let _ = std::thread::Builder::new()
            .name("tamma-agent-channel".into())
            .spawn(move || {
                while let Ok(rec) = recv.recv() {
                    let Some(wf) = worker.upgrade() else { break };
                    if let Err(e) = wf.record_tool_approval(&rec) {
                        tracing::warn!(error = %e, "recording a tool approval in the agent channel failed");
                    }
                }
            });
        Arc::new(Self {
            wf: weak,
            queue: Mutex::new(send),
        })
    }
}

impl tamma_providers::turns::AgentChannel for AgentChannelBridge {
    fn project_for(&self, workflow_id: &str) -> Option<String> {
        self.wf.upgrade()?.project_of_workflow(workflow_id)
    }

    fn tool_approval(&self, record: tamma_providers::turns::AgentToolApproval) {
        let queue = self.queue.lock().unwrap_or_else(|p| p.into_inner());
        let _ = queue.send(record);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_reduce_locally() {
        assert_eq!(
            HelpLabel::reduce("Use the default timeout"),
            HelpLabel::UseDefault
        );
        assert_eq!(HelpLabel::reduce("Skip this test for now"), HelpLabel::Skip);
        assert_eq!(
            HelpLabel::reduce("Proceed with the migration"),
            HelpLabel::Proceed
        );
        assert_eq!(
            HelpLabel::reduce("Change the scope to only the API"),
            HelpLabel::ChangeScope
        );
        assert_eq!(HelpLabel::reduce("Paint it blue"), HelpLabel::Other);
    }
}
