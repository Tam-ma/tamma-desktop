//! Run timing: where one workflow run's wall time went, read from the event store (store A)
//! only. Nothing here writes.
//!
//! The run starts at the person's request that started it (the chat message whose
//! `workflow.start` call named the run) or, without one, at `WORKFLOW.RUN.STARTED`. It ends at
//! `WORKFLOW.RUN.COMPLETED`, or at the run's last event while it is still going.
//!
//! The run is cut into phases that follow each other with no gap: the request (from the message
//! to the run's start), requirements, then one phase per stage (a stage runs from the previous
//! phase's end to its `WORKFLOW.STAGE.COMPLETED`), then the completion check. A stage that ran a
//! coding or debugging run is cut into that run's steps.
//!
//! Every millisecond of every phase goes to exactly one bucket, so the buckets add up to the
//! wall time by construction. When several things overlap, the first in this list wins:
//!
//! 1. `person`: waiting on the person (tool approvals, questions, cards, gates). A tool
//!    approval runs from the streamed turn's `approval_requested` to its `approval_resolved`
//!    (paired on `request_id`), named by the escalated audit made with it; without streamed
//!    asks, from the escalated audit to the next audit for the same action.
//! 2. `repair`: a repair round (the turn after `WORKFLOW.LIFECYCLE.REPAIR_REQUESTED`) or a retry
//!    (the Orchestrator turn after a failed `workflow.start`).
//! 3. `tools`: a tool call (`ACT.TOOL.STARTED` / `ACT.TOOL.COMPLETED`, paired on `turnId` and
//!    `toolCallId`: call ids are unique only within one harness session), or, in a run without
//!    act events, the streamed turn's `tool_call_started` / `tool_call_completed` (paired on
//!    `turnId` and `call_id`).
//! 4. `agent`: a model turn (`COST.TURN.RECORDED`: its end and duration, or the duration on the
//!    turn's `ACT.SESSION.ENDED` when the record has none). Without tool events, tool time stays
//!    inside the turn's agent time.
//! 5. `tamma`: no turn and no wait, but Tamma recorded its own steps in the gap (documents,
//!    stage changes, push, merge): the gap up to the last such event.
//! 6. `unexplained`: the rest. Never hidden: it is its own bucket and its own delay lines.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::Serialize;
use serde_json::Value;
use tamma_core::StoredEvent;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// Every event type the model reads. The daemon reads only these from the store.
pub(crate) const TYPES: &[&str] = &[
    "WORKFLOW.RUN.STARTED",
    "WORKFLOW.RUN.COMPLETED",
    "WORKFLOW.RUN.FAILED",
    "WORKFLOW.RUN.CANCELLED",
    "WORKFLOW.RUN.NOT_DONE",
    "WORKFLOW.RUN.WAITING",
    "WORKFLOW.RUN.RESUMED",
    "WORKFLOW.STAGE.STARTED",
    "WORKFLOW.STAGE.COMPLETED",
    "WORKFLOW.STAGE.FAILED",
    "WORKFLOW.INPUTS.RECORDED",
    "WORKFLOW.LIFECYCLE.REPAIR_REQUESTED",
    "WORKFLOW.LIFECYCLE.REPAIR_ENDED",
    "WORKFLOW.LIFECYCLE.RESUMED",
    "WORKFLOW.BOOKMARK.OPENED",
    "WORKFLOW.BOOKMARK.CONSUMED",
    "WORKFLOW.ACCEPTANCE.REQUESTED",
    "WORKFLOW.EFFECT.COMPLETED",
    "WORKFLOW.VISUAL_VERIFY.COMPLETED",
    "WORKFLOW.PREMERGE.CHECKED",
    "WORKFLOW.COMPLETION.CHECKED",
    "WORKFLOW.EXACT_STRING.MUTATED",
    "WORKFLOW.WORKTREE.CREATED",
    "TASK.GATE.OPENED",
    "TASK.GATE.RESOLVED",
    "ORC.ACCEPTANCE.ROUTED",
    "ORC.MESSAGE.SUBMITTED",
    "ORC.TOOL.COMPLETED",
    "ORC.TOOL.APPROVAL_REQUIRED",
    "ORC.TOOL.FAILED",
    // What a switched Orchestrator read before it acted (`tamma_workflows::orc::subthreads`).
    "ORC.CONTEXT.READ",
    // How big each section of an Orchestrator turn's prompt was (sizes only).
    "ORC.PROMPT.SIZED",
    "REQUIREMENTS.RUN.STARTED",
    "REQUIREMENTS.RUN.STEPPED",
    "REQUIREMENTS.RUN.WAITING",
    "REQUIREMENTS.RUN.ANSWERED",
    "REQUIREMENTS.RUN.COMPLETED",
    "DEVRUN.RUN.STARTED",
    "DEVRUN.RUN.STEPPED",
    "DEVRUN.RUN.WAITING",
    "DEVRUN.RUN.ANSWERED",
    "DEVRUN.RUN.COMPLETED",
    "DOCUMENT.PRODUCE.RECORDED",
    "DOCUMENT.VALIDATE.PASSED",
    "DOCUMENT.ACCEPT.RECORDED",
    "DOCUMENT.REVIEW.RECORDED",
    "CHECKPOINT.CAPTURE.SUCCEEDED",
    "SUBTHREAD.SPAWN.RECORDED",
    "SUBTHREAD.STATUS.CHANGED",
    "COST.TURN.RECORDED",
    "PROVIDER_RUN.FINISH.SUCCEEDED",
    "PROVIDER_RUN.ROLE.RESOLVED",
    "PROVIDER_FAILOVER.SELECT.SUCCEEDED",
    "DECISION.AUDIT.MADE",
    "DECISION.APPROVAL.REQUESTED",
    "ACT.TOOL.STARTED",
    "ACT.TOOL.COMPLETED",
    "PROVIDER_RUN.TURN.STREAMED",
    "ACT.SESSION.ENDED",
    "ACT.SESSION.STARTED",
];

/// A Tamma gap or an unexplained gap shorter than this stays in the buckets but gets no delay
/// line of its own.
const DELAY_LINE_MIN_MS: i64 = 1000;
/// How far before a turn's start its `WORKFLOW.INPUTS.RECORDED` may be... after it: the inputs
/// are recorded just before the turn starts, so a little clock skew is allowed.
const INPUTS_AFTER_START_MS: i64 = 2000;
/// Most turns, delays and answers in one reply (each list keeps its longest).
const MAX_ROWS: usize = 300;
/// Most steps per phase in one reply.
const MAX_STEPS: usize = 40;
/// How far apart a streamed approval ask and its escalated audit may be recorded.
const ASK_AUDIT_MS: i64 = 2_000;

/// The run's timing, as `workflow.timing` returns it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RunTiming {
    pub workflow_id: String,
    pub definition_id: Option<String>,
    /// `completed`, `failed`, `cancelled`, `not_done` or `running` (no end event yet).
    pub status: String,
    pub started_at_ms: i64,
    /// `request_message` (the chat message that started it), `start_card` (the card a click
    /// started it from, when the message isn't stored) or `workflow_started`.
    pub start_source: &'static str,
    pub ended_at_ms: i64,
    /// `workflow_completed` (or the run's other end event) or `last_event` while running.
    pub end_source: &'static str,
    pub wall_ms: i64,
    pub buckets: Buckets,
    pub person: PersonSplit,
    /// Tool time is its own bucket only when the run recorded tool events.
    pub tools_separable: bool,
    pub phases: Vec<Phase>,
    pub delays: Vec<Delay>,
    pub turns: Vec<Turn>,
    pub answers: Vec<Answer>,
    /// Each test run with one asked exact string changed (the completion check's runtime
    /// evidence), with what it cost.
    pub mutations: Vec<Mutation>,
    /// Rows left out of each list to keep the reply bounded.
    pub truncated: Truncated,
    /// What the events could not tell, and why.
    pub notes: Vec<Note>,
}

/// How many rows each list left out (the shortest ones), so the reply stays under the IPC
/// frame limit however long the run.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct Truncated {
    pub turns: u32,
    pub delays: u32,
    pub answers: u32,
    pub mutations: u32,
    /// Steps, over all phases.
    pub steps: u32,
}

/// Milliseconds per bucket. They add up to the wall time of what they describe.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct Buckets {
    pub agent_ms: i64,
    pub tools_ms: i64,
    pub person_ms: i64,
    pub repair_ms: i64,
    pub tamma_ms: i64,
    pub unexplained_ms: i64,
}

impl Buckets {
    pub fn total(&self) -> i64 {
        self.agent_ms
            + self.tools_ms
            + self.person_ms
            + self.repair_ms
            + self.tamma_ms
            + self.unexplained_ms
    }

    fn add(&mut self, cat: Cat, ms: i64) {
        match cat {
            Cat::Person => self.person_ms += ms,
            Cat::Repair => self.repair_ms += ms,
            Cat::Tool => self.tools_ms += ms,
            Cat::Agent => self.agent_ms += ms,
            Cat::Tamma => self.tamma_ms += ms,
            Cat::Unexplained => self.unexplained_ms += ms,
        }
    }

    fn sum(&mut self, other: &Buckets) {
        self.agent_ms += other.agent_ms;
        self.tools_ms += other.tools_ms;
        self.person_ms += other.person_ms;
        self.repair_ms += other.repair_ms;
        self.tamma_ms += other.tamma_ms;
        self.unexplained_ms += other.unexplained_ms;
    }
}

/// Waiting on the person, split by what was asked. Counts every wait; the milliseconds are the
/// waits' own lengths (an overlap is counted once in `Buckets::person_ms`, here in each).
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct PersonSplit {
    pub tool_approvals: u32,
    pub tool_approval_ms: i64,
    /// Questions, cards and gates.
    pub cards: u32,
    pub card_ms: i64,
    /// A run that stopped (not done, failed) until the person resumed it.
    pub pauses: u32,
    pub pause_ms: i64,
    /// The person's later messages in the chat thread that asked for the run.
    pub replies: u32,
    pub reply_ms: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Phase {
    /// `request`, `requirements`, `stage` or `completion`.
    pub kind: &'static str,
    /// The stage id for a stage, else the kind.
    pub id: String,
    /// The sub-thread's title and agent, when the stage had one.
    pub title: Option<String>,
    pub agent: Option<String>,
    /// Who did the stage (`agent`, `cloud` or `tamma`), from `WORKFLOW.STAGE.STARTED`.
    pub actor: Option<String>,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    /// `request_message`, `start_card`, `workflow_started`, `requirements_started`, `previous_end` (no
    /// stage start event: the stage starts where the previous phase ended) or `stage_started`
    /// (the stage starts where the previous phase ended, and its `before_start` step runs to
    /// its `WORKFLOW.STAGE.STARTED`).
    pub start_source: &'static str,
    pub wall_ms: i64,
    pub buckets: Buckets,
    /// Model turns that started in this phase. Zero: Tamma did this phase itself.
    pub turns: u32,
    /// Tool calls Tamma's rules allowed without asking anyone.
    pub auto_allowed_tool_calls: u32,
    /// Agent asks the Orchestrator answered itself (allowed or refused), bound by a rule: its
    /// decisions, not waits on the person.
    pub orchestrator_answered_tool_calls: u32,
    /// Unclear asks the Orchestrator's model allowed (`decider: llm_judged`).
    pub llm_judged_tool_calls: u32,
    /// How long asking turns waited on the Orchestrator's model in this phase, whatever it
    /// answered (`routing.judge.delayMs`): the LLM path's delay, apart from the rules' own.
    pub llm_judge_ms: u64,
    /// Automatic answers (no person) that took longer than the accepted delay (10 ms, the
    /// audit's `delayMs`): each is a defect.
    pub slow_auto_approvals: u32,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Step {
    /// The step's id (`design`, `red`, …), or `before_steps` / `after_steps` for the stage's
    /// time before its first step and after its run ended.
    pub id: String,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub wall_ms: i64,
    pub buckets: Buckets,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Delay {
    /// `tool_approval`, `question`, `reply`, `card`, `gate`, `acceptance`, `paused`, `repair`,
    /// `retry`, `tamma` or `unexplained`.
    pub kind: &'static str,
    pub phase: String,
    pub step: Option<String>,
    pub started_at_ms: i64,
    pub ms: i64,
    /// Machine-readable cause: an action id and reason code, violation codes, event types.
    pub cause: String,
    /// `person`, `orchestrator` or `rules`, for waits.
    pub answered_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Turn {
    pub index: u32,
    pub turn_id: String,
    pub phase: String,
    pub step: Option<String>,
    pub sub_thread: Option<String>,
    pub agent: Option<String>,
    pub role: Option<String>,
    /// The Brain step's original raw role (for debugging), when a Brain step drove the turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brain_role: Option<String>,
    pub work_role: Option<String>,
    /// The ranking role that chose the account, when a legacy record names one apart from `role`.
    pub routing_role: Option<String>,
    /// The role the step's inputs name (`WORKFLOW.INPUTS.RECORDED`).
    pub inputs_role: Option<String>,
    /// Set when the recorded role contradicts the inputs or is a routing role, not the step's.
    pub role_flag: Option<&'static str>,
    pub account: Option<String>,
    pub provider: Option<String>,
    /// The model routing asked for: the record's `requested_model`, the provider run's `model`,
    /// or the record's `model` when its source says it is the one asked for (`selected`).
    /// Never filled from the actual model.
    pub requested_model: Option<String>,
    /// The model the tool reported running: the record's `model` when its `model_source` is
    /// `reported`. `None` (unknown) otherwise, a record without a source included; never a
    /// guess (the provider run's `actualModel` is the same resolved model, whatever its source).
    pub actual_model: Option<String>,
    /// The turn record's `model_source` (`reported`, `selected`, `account_default`, `catalog`,
    /// `unresolved`), when it has one.
    pub model_source: Option<String>,
    /// The provider CLI the turn ran, from its `ACT.SESSION.STARTED`. `None` for a turn
    /// recorded before session starts named it.
    pub cli: Option<TurnCli>,
    pub resumed: Option<bool>,
    pub fell_back: Option<bool>,
    pub fallback_reason: Option<String>,
    pub tokens: Tokens,
    pub cost_usd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_basis: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_source: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub incomplete_pricing: bool,
    pub started_at_ms: i64,
    pub ms: i64,
    /// Set for a repair round or a retry: the violation codes or the failure.
    pub repair: Option<String>,
    /// An Orchestrator turn's prompt, section by section (`ORC.PROMPT.SIZED`: the newest the
    /// project recorded at or before the turn started). Sizes only; `None` for other turns
    /// and for turns recorded before prompts were sized.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_sections: Option<Vec<PromptSection>>,
}

/// One section of an Orchestrator turn's prompt: what it is, how many entries, how many
/// characters.
#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct PromptSection {
    pub item: String,
    pub entries: u64,
    pub chars: u64,
}

/// A turn's provider CLI as its session start recorded it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TurnCli {
    /// `program` (a program Tamma found), `bundled` (the Agent SDK's own CLI) or `none` (the
    /// account runs no CLI). `None` when the record names no kind.
    pub kind: Option<String>,
    pub name: Option<String>,
    /// `unknown` when the CLI's version couldn't be read.
    pub version: Option<String>,
    /// Where it was found, the home folder shown as `~`.
    pub path: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct Tokens {
    pub input: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub output: Option<u64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Answer {
    /// `tool_approval`, `question`, `reply`, `card`, `gate`, `acceptance` or `paused`.
    pub kind: &'static str,
    pub subject: String,
    pub phase: String,
    /// `person`, `orchestrator`, `rules`, or the event's own word for anything else.
    pub answered_by: String,
    pub asked_at_ms: i64,
    pub wait_ms: i64,
}

/// One run of the confirmed test command with one point of an asked exact string changed
/// (`WORKFLOW.EXACT_STRING.MUTATED`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Mutation {
    /// When the completion check recorded it.
    pub recorded_at_ms: i64,
    /// The asked item or criterion that gave the string.
    pub origin: String,
    /// Which place of the string in the added code (1-based).
    pub occurrence: u64,
    /// `first`, `last` or `inner`.
    pub point: String,
    /// Whether a test that passed before failed with the change.
    pub caught: bool,
    pub failed_tests: u64,
    pub ms: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Note {
    /// `no_tool_events`, `stage_start_inferred`, `unpaired_wait`, `chat_turns_in_window`,
    /// `turn_without_duration`, `bad_timestamp`, `still_running`, `unpaired_tool_call`,
    /// `truncated`.
    pub code: &'static str,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Cat {
    Person,
    Repair,
    Tool,
    Agent,
    Tamma,
    Unexplained,
}

/// One event with its time.
struct Ev<'a> {
    ms: i64,
    seq: u64,
    ty: &'a str,
    p: &'a Value,
    e: &'a StoredEvent,
}

impl Ev<'_> {
    fn s(&self, key: &str) -> Option<&str> {
        self.p.get(key).and_then(Value::as_str)
    }
}

struct Interval {
    start: i64,
    end: i64,
    cat: Cat,
}

/// Parses an RFC 3339 timestamp to Unix milliseconds.
fn parse_ms(rfc3339: &str) -> Option<i64> {
    let t = OffsetDateTime::parse(rfc3339, &Rfc3339).ok()?;
    i64::try_from(t.unix_timestamp_nanos() / 1_000_000).ok()
}

/// Longest closed code shown.
const MAX_CODE_CHARS: usize = 80;

/// A code cut to [`MAX_CODE_CHARS`], with anything but letters, digits and `._:-` dropped.
fn clip(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
        .take(MAX_CODE_CHARS)
        .collect()
}

/// The sections of the newest Orchestrator prompt project `project` sized at or before `at`.
fn prompt_sections_at(evs: &[Ev], project: Option<&str>, at: i64) -> Option<Vec<PromptSection>> {
    let sized = evs
        .iter()
        .filter(|e| e.ty == "ORC.PROMPT.SIZED" && e.e.tag("projectId") == project && e.ms <= at)
        .max_by_key(|e| (e.ms, e.seq))?;
    serde_json::from_value(sized.p.get("sections")?.clone()).ok()
}

fn u64_at(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

fn str_at(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// Who answered, from an event's own word for it.
fn answerer(raw: &str) -> String {
    if raw.starts_with("local-uid:") || raw == "person" || raw == "user" {
        "person".into()
    } else if raw.starts_with("orc:") || raw == "orc" || raw == "orchestrator" {
        "orchestrator".into()
    } else {
        raw.to_owned()
    }
}

/// How a chat asked for a run (see [`request`]).
pub(crate) struct Request<'a> {
    /// The `workflow.start` that started the run.
    pub done: &'a StoredEvent,
    /// The "Start the work?" card (`ORC.TOOL.APPROVAL_REQUIRED`), when the start waited for a
    /// click.
    pub card: Option<&'a StoredEvent>,
    /// The id of the message that asked, from the start or its card.
    pub trigger_id: Option<&'a str>,
    /// The asking chat thread's messages, from its first to the one that asked, after any
    /// earlier start the same thread asked for. Empty when the asking message isn't in the
    /// events.
    pub thread: Vec<&'a StoredEvent>,
}

/// How a chat asked for `wf`, from events in seq order: the `workflow.start` that named it,
/// its card (by `proposalId`), the message that asked (by `messageId`, from the start or its
/// card), and that message's chat thread (`orcId`) back to the thread's previous start.
pub(crate) fn request<'a>(wf: &str, events: &[&'a StoredEvent]) -> Option<Request<'a>> {
    let s = |e: &'a StoredEvent, k: &str| e.payload.get(k).and_then(Value::as_str);
    let is = |e: &StoredEvent, ty: &str| e.event_type.as_str() == ty;
    let is_start =
        |e: &'a StoredEvent| is(e, "ORC.TOOL.COMPLETED") && s(e, "tool") == Some("workflow.start");
    // The latest event of a type before `before` whose `key` is `id`.
    let last = |ty: &str, key: &str, id: &str, before: &StoredEvent| {
        events
            .iter()
            .copied()
            .filter(|e| e.seq < before.seq && is(e, ty))
            .rfind(|e| s(e, key) == Some(id))
    };
    let card_of = |start: &'a StoredEvent| {
        s(start, "proposalId")
            .and_then(|p| last("ORC.TOOL.APPROVAL_REQUIRED", "proposalId", p, start))
    };
    let message_of = |start: &'a StoredEvent| {
        let id =
            s(start, "messageId").or_else(|| card_of(start).and_then(|c| s(c, "messageId")))?;
        last("ORC.MESSAGE.SUBMITTED", "messageId", id, start)
    };
    // The chat thread a start was asked from: its own tag, its card's, or its message's.
    let thread_of = |start: &'a StoredEvent| {
        start
            .tag("orcId")
            .or_else(|| card_of(start).and_then(|c| c.tag("orcId")))
            .or_else(|| message_of(start).and_then(|m| m.tag("orcId")))
    };
    let done = *events
        .iter()
        .find(|e| is(e, "ORC.TOOL.COMPLETED") && s(e, "workflowId") == Some(wf))?;
    let card = card_of(done);
    let trigger_id = s(done, "messageId").or_else(|| card.and_then(|c| s(c, "messageId")));
    let thread = match message_of(done) {
        None => Vec::new(),
        Some(trigger) => match trigger.tag("orcId") {
            None => vec![trigger],
            Some(orc) => {
                // An earlier start asked from the same thread closes the request before it.
                let after = events
                    .iter()
                    .copied()
                    .filter(|e| e.seq < trigger.seq && is_start(e))
                    .filter(|e| s(e, "workflowId") != Some(wf) && thread_of(e) == Some(orc))
                    .map(|e| e.seq)
                    .max();
                events
                    .iter()
                    .copied()
                    .filter(|e| is(e, "ORC.MESSAGE.SUBMITTED") && e.tag("orcId") == Some(orc))
                    .filter(|e| e.seq <= trigger.seq && after.is_none_or(|a| e.seq > a))
                    .collect()
            }
        },
    };
    Some(Request {
        done,
        card,
        trigger_id,
        thread,
    })
}

/// The ids that are a run's own: the workflow, its threads (`{wf}:…`), its requirements run and
/// its coding or debugging runs.
pub(crate) struct RunIds {
    wf: String,
    prefix: String,
    pub(crate) req_run: Option<String>,
    pub(crate) dev_runs: HashSet<String>,
}

impl RunIds {
    pub(crate) fn of(wf: &str, events: &[StoredEvent]) -> Self {
        let is = |e: &StoredEvent, ty: &str| {
            e.event_type.as_str() == ty
                && e.payload.get("workId").and_then(Value::as_str) == Some(wf)
        };
        let run = |e: &StoredEvent| {
            e.payload
                .get("runId")
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        RunIds {
            wf: wf.to_owned(),
            prefix: format!("{wf}:"),
            req_run: events
                .iter()
                .find(|e| is(e, "REQUIREMENTS.RUN.STARTED"))
                .and_then(run),
            dev_runs: events
                .iter()
                .filter(|e| is(e, "DEVRUN.RUN.STARTED"))
                .filter_map(run)
                .collect(),
        }
    }

    pub(crate) fn contains(&self, id: &str) -> bool {
        id == self.wf
            || id.starts_with(&self.prefix)
            || self.req_run.as_deref() == Some(id)
            || self.dev_runs.contains(id)
    }
}

/// A run's end events and the status each stands for.
pub(crate) const END_TYPES: &[(&str, &str)] = &[
    ("WORKFLOW.RUN.COMPLETED", "completed"),
    ("WORKFLOW.RUN.FAILED", "failed"),
    ("WORKFLOW.RUN.CANCELLED", "cancelled"),
    ("WORKFLOW.RUN.NOT_DONE", "not_done"),
];

/// The run's timing, or `None` when the events hold no `WORKFLOW.RUN.STARTED` for it.
pub fn build(workflow_id: &str, events: &[StoredEvent]) -> Option<RunTiming> {
    let mut notes = Vec::new();
    let mut evs: Vec<Ev> = Vec::with_capacity(events.len());
    let mut bad_times = 0u32;
    for e in events {
        match parse_ms(&e.recorded_at) {
            Some(ms) => evs.push(Ev {
                ms,
                seq: e.seq.get(),
                ty: e.event_type.as_str(),
                p: &e.payload,
                e,
            }),
            None => bad_times += 1,
        }
    }
    if bad_times > 0 {
        notes.push(Note {
            code: "bad_timestamp",
            detail: format!("{bad_times} event(s) with an unreadable time were left out"),
        });
    }
    evs.sort_by_key(|e| e.seq);
    evs.dedup_by_key(|e| e.seq);
    let wf = workflow_id;
    let wf_prefix = format!("{wf}:");
    let started = evs
        .iter()
        .find(|e| e.ty == "WORKFLOW.RUN.STARTED" && e.s("workflow_id") == Some(wf))?;
    let wf_start = started.ms;
    let definition_id = started.s("definition_id").map(str::to_owned);

    // The request that started the run: the first message of the chat thread that asked.
    let sorted: Vec<&StoredEvent> = evs.iter().map(|e| e.e).collect();
    let req = request(wf, &sorted);
    let trigger = req.as_ref().and_then(|r| r.trigger_id);
    let message = req
        .as_ref()
        .and_then(|r| r.thread.first())
        .and_then(|m| parse_ms(&m.recorded_at))
        .filter(|ms| *ms <= wf_start);
    let card_ms = req
        .as_ref()
        .and_then(|r| r.card)
        .and_then(|c| parse_ms(&c.recorded_at))
        .filter(|ms| *ms <= wf_start);
    let (start, start_source) = match (message, card_ms) {
        (Some(ms), _) => (ms, "request_message"),
        (None, Some(ms)) => (ms, "start_card"),
        (None, None) => (wf_start, "workflow_started"),
    };
    // The "Start the work?" card, from its ask to the start the click made.
    let start_card = req.as_ref().and_then(|r| {
        let card = r.card?;
        let subject = match card.payload.get("flowKind").and_then(Value::as_str) {
            Some(kind) => format!("start: {}", clip(kind)),
            None => "start".to_owned(),
        };
        Some((
            parse_ms(&card.recorded_at)?,
            parse_ms(&r.done.recorded_at)?,
            subject,
        ))
    });

    let ids = RunIds::of(wf, events);
    let (req_run, dev_runs) = (&ids.req_run, &ids.dev_runs);
    let is_ours = |id: Option<&str>| id.is_some_and(|id| ids.contains(id));
    let related = |e: &Ev| {
        e.e.tag("workflowId") == Some(wf)
            || [
                "workflow_id",
                "workflowId",
                "workId",
                "runId",
                "run_id",
                "agent_id",
            ]
            .iter()
            .any(|k| is_ours(e.s(k)))
    };

    // The end.
    // A run that ended and was resumed goes on: it ends at its last end with no resume after
    // it. Each end that was resumed is a pause, from the end to the resume.
    let mut ends: Vec<(&Ev, &'static str)> = Vec::new();
    let mut pauses: Vec<(i64, i64, String, String)> = Vec::new();
    for e in evs.iter().filter(|e| e.s("workflow_id") == Some(wf)) {
        if let Some((_, status)) = END_TYPES.iter().find(|(ty, _)| *ty == e.ty) {
            ends.push((e, status));
        } else if e.ty == "WORKFLOW.RUN.RESUMED" {
            // The same end the run would have ended at: the first since the last resume.
            if let Some((end, status)) = ends.first().copied() {
                let status = end.s("status").unwrap_or(status).to_owned();
                let by = answerer(e.s("resumed_by").unwrap_or("unknown"));
                pauses.push((end.ms, e.ms, status, by));
            }
            ends.clear();
        }
    }
    let end_event = ends.first().copied();
    let (end, end_source, status) = match end_event {
        Some((e, status)) => (
            e.ms,
            "workflow_completed",
            e.s("status").unwrap_or(status).to_owned(),
        ),
        None => {
            let last = evs
                .iter()
                .filter(|e| related(e))
                .map(|e| e.ms)
                .max()
                .unwrap_or(wf_start);
            notes.push(Note {
                code: "still_running",
                detail: "no end event yet: the run is timed up to its last event".into(),
            });
            (last, "last_event", "running".to_owned())
        }
    };
    let end = end.max(start);

    // Sub-threads: title and agent per sub-thread id. A review sub-thread may have only status
    // changes, no spawn.
    let mut sub_threads: Vec<(String, String, String)> = Vec::new();
    for e in evs.iter().filter(|e| {
        matches!(
            e.ty,
            "SUBTHREAD.SPAWN.RECORDED" | "SUBTHREAD.STATUS.CHANGED"
        )
    }) {
        if let (Some(id), Some(title), Some(agent)) =
            (e.s("subThreadId"), e.s("title"), e.s("agent"))
        {
            if id.starts_with(&wf_prefix) && !sub_threads.iter().any(|(i, _, _)| i == id) {
                sub_threads.push((id.to_owned(), title.to_owned(), agent.to_owned()));
            }
        }
    }
    let sub_thread_of = |stage: &str| {
        let exact = format!("{wf}:{stage}");
        let nested = format!("{exact}:");
        sub_threads
            .iter()
            .find(|(id, _, _)| *id == exact)
            .or_else(|| {
                sub_threads
                    .iter()
                    .find(|(id, _, _)| id.starts_with(&nested))
            })
            .map(|(_, t, a)| (t.clone(), a.clone()))
    };

    // ── phases ──
    let mut phases: Vec<Phase> = Vec::new();
    let mut cursor = start;
    let push_phase = |phases: &mut Vec<Phase>,
                      kind: &'static str,
                      id: String,
                      sub: Option<(String, String)>,
                      from: i64,
                      to: i64,
                      start_source: &'static str| {
        let to = to.clamp(from, end);
        let (title, agent) = sub.unzip();
        phases.push(Phase {
            kind,
            id,
            title,
            agent,
            actor: None,
            started_at_ms: from,
            ended_at_ms: to,
            start_source,
            wall_ms: to - from,
            buckets: Buckets::default(),
            turns: 0,
            auto_allowed_tool_calls: 0,
            orchestrator_answered_tool_calls: 0,
            llm_judged_tool_calls: 0,
            llm_judge_ms: 0,
            slow_auto_approvals: 0,
            steps: Vec::new(),
        });
        to
    };
    if start < wf_start {
        cursor = push_phase(
            &mut phases,
            "request",
            "request".into(),
            None,
            start,
            wf_start,
            start_source,
        );
    }
    if let Some(run) = req_run {
        let done = evs
            .iter()
            .find(|e| e.ty == "REQUIREMENTS.RUN.COMPLETED" && e.s("runId") == Some(run))
            .map(|e| e.ms);
        let first_stage = evs
            .iter()
            .find(|e| e.ty == "WORKFLOW.STAGE.COMPLETED" && e.s("workflow_id") == Some(wf))
            .map(|e| e.ms);
        let to = done.or(first_stage).unwrap_or(end);
        let source = if phases.is_empty() {
            "workflow_started"
        } else {
            "requirements_started"
        };
        cursor = push_phase(
            &mut phases,
            "requirements",
            "requirements".into(),
            None,
            cursor,
            to,
            source,
        );
    }
    let mut inferred_starts = 0u32;
    // Stage starts (`WORKFLOW.STAGE.STARTED`): the latest for the stage before it completed.
    let mut stage_started: HashMap<&str, (i64, Option<String>)> = HashMap::new();
    for e in evs
        .iter()
        .filter(|e| e.ty == "WORKFLOW.STAGE.STARTED" && e.s("workflow_id") == Some(wf))
    {
        if let Some(stage) = e.s("stage_id") {
            stage_started.insert(stage, (e.ms, str_at(e.p, "actor")));
        }
    }
    let mut held: Vec<(usize, i64)> = Vec::new();
    let mut push_actor: Option<String> = None;
    for e in evs
        .iter()
        .filter(|e| e.ty == "WORKFLOW.STAGE.COMPLETED" && e.s("workflow_id") == Some(wf))
    {
        let Some(stage) = e.s("stage_id") else {
            continue;
        };
        let began = stage_started.remove(stage).filter(|(ms, _)| *ms <= e.ms);
        let source = if began.is_some() {
            "stage_started"
        } else if phases.is_empty() {
            "workflow_started"
        } else {
            inferred_starts += 1;
            "previous_end"
        };
        if let Some((ms, actor)) = &began {
            held.push((phases.len(), *ms));
            push_actor = actor.clone();
        }
        cursor = push_phase(
            &mut phases,
            "stage",
            stage.to_owned(),
            sub_thread_of(stage),
            cursor,
            e.ms,
            source,
        );
        if let Some(last) = phases.last_mut() {
            last.actor = push_actor.take();
        }
    }
    if inferred_starts > 0 {
        notes.push(Note {
            code: "stage_start_inferred",
            detail: format!(
                "{inferred_starts} stage(s) have no start event: each starts where the previous \
                 phase ended"
            ),
        });
    }
    if end > cursor || phases.is_empty() {
        let source = if phases.is_empty() {
            "workflow_started"
        } else {
            "previous_end"
        };
        push_phase(
            &mut phases,
            "completion",
            "completion".into(),
            None,
            cursor,
            end,
            source,
        );
    }

    // Steps: requirements steps, and the coding or debugging run's steps inside its stage.
    let mut markers: Vec<(i64, String)> = Vec::new();
    let mut step_ends: Vec<i64> = Vec::new();
    for e in &evs {
        let ours_req = req_run.as_deref().is_some_and(|r| e.s("runId") == Some(r));
        let ours_dev = e.s("runId").is_some_and(|r| dev_runs.contains(r));
        match e.ty {
            "REQUIREMENTS.RUN.STEPPED" if ours_req => {
                markers.push((e.ms, e.s("stage").unwrap_or("step").to_owned()));
            }
            "DEVRUN.RUN.STEPPED" if ours_dev => {
                markers.push((e.ms, e.s("stage").unwrap_or("step").to_owned()));
            }
            "DEVRUN.RUN.COMPLETED" if ours_dev => step_ends.push(e.ms),
            _ => {}
        }
    }
    for (i, p) in phases.iter_mut().enumerate() {
        let (from, to) = (p.started_at_ms, p.ended_at_ms);
        // A stage held before it started: from the previous phase's end to its start.
        let began = held
            .iter()
            .find(|(h, _)| *h == i)
            .map(|(_, ms)| (*ms).clamp(from, to));
        let inside: Vec<&(i64, String)> = markers
            .iter()
            .filter(|(ms, _)| *ms >= from && *ms < to)
            .collect();
        let Some(first) = inside.first().map(|m| m.0) else {
            if let Some(b) = began.filter(|b| *b > from) {
                p.steps = [("before_start", from, b), ("stage", b, to)]
                    .into_iter()
                    .filter(|(_, a, z)| z > a)
                    .map(|(id, a, z)| Step {
                        id: id.into(),
                        started_at_ms: a,
                        ended_at_ms: z,
                        wall_ms: z - a,
                        buckets: Buckets::default(),
                    })
                    .collect();
            }
            continue;
        };
        let mut spans: Vec<(String, i64, i64)> = match began.filter(|b| *b > from && *b <= first) {
            Some(b) => vec![
                ("before_start".into(), from, b),
                ("before_steps".into(), b, first),
            ],
            None => vec![("before_steps".into(), from, first)],
        };
        // Each step runs to the next step or to its run's end, whichever comes first; the
        // time between one run's end and the next run's first step is its own span, so a stage
        // with several coding runs still adds up.
        for (i, (ms, id)) in inside.iter().enumerate() {
            let next = inside.get(i + 1).map_or(to, |n| n.0);
            let run_end = step_ends
                .iter()
                .copied()
                .filter(|e| *e > *ms && *e < next)
                .min();
            let stop = run_end.unwrap_or(next);
            spans.push((id.clone(), *ms, stop));
            if stop < next {
                let gap = if i + 1 == inside.len() {
                    "after_steps"
                } else {
                    "between_runs"
                };
                spans.push((gap.into(), stop, next));
            }
        }
        p.steps = spans
            .into_iter()
            .filter(|(_, a, b)| b > a)
            .map(|(id, a, b)| Step {
                id,
                started_at_ms: a,
                ended_at_ms: b,
                wall_ms: b - a,
                buckets: Buckets::default(),
            })
            .collect();
    }

    // ── turns ──
    let finishes: HashMap<&str, &Ev> = evs
        .iter()
        .filter(|e| e.ty == "PROVIDER_RUN.FINISH.SUCCEEDED")
        .filter_map(|e| e.s("attemptId").map(|id| (id, e)))
        .collect();
    let inputs: Vec<&Ev> = evs
        .iter()
        .filter(|e| e.ty == "WORKFLOW.INPUTS.RECORDED")
        .filter(|e| is_ours(e.s("workflow_id")) || is_ours(e.s("run_id")))
        .collect();
    let mut inputs_used = vec![false; inputs.len()];
    struct SessionStart<'a> {
        seq: u64,
        ms: i64,
        attempt_id: Option<&'a str>,
        cli: Option<TurnCli>,
    }
    struct SessionEnd<'a> {
        attempt_id: Option<&'a str>,
        duration_ms: i64,
    }
    // Every session start and end per turn key (`live_turn_id` or legacy `turn_id`), in event
    // order, so retries that switch CLI (e.g. Claude → Codex) each match their own session start
    // and never borrow duration from another attempt or extend before workflow start.
    let mut session_starts: HashMap<&str, Vec<SessionStart<'_>>> = HashMap::new();
    for e in evs.iter().filter(|e| e.ty == "ACT.SESSION.STARTED") {
        if let Some(turn) = e.s("turnId") {
            let cli = e.p.get("cli").map(|cli| TurnCli {
                kind: str_at(cli, "kind"),
                name: str_at(cli, "name"),
                version: str_at(cli, "version"),
                path: str_at(cli, "path"),
            });
            session_starts.entry(turn).or_default().push(SessionStart {
                seq: e.seq,
                ms: e.ms,
                attempt_id: e.s("attemptId"),
                cli,
            });
        }
    }
    let mut session_ends: HashMap<&str, Vec<SessionEnd<'_>>> = HashMap::new();
    for e in evs.iter().filter(|e| e.ty == "ACT.SESSION.ENDED") {
        if let (Some(turn), Some(dur)) = (e.s("turnId"), u64_at(e.p, "durationMs")) {
            session_ends.entry(turn).or_default().push(SessionEnd {
                attempt_id: e.s("attemptId"),
                duration_ms: dur as i64,
            });
        }
    }
    let mut chat_turns = 0u32;
    let mut no_duration = 0u32;
    let mut incomplete_pricing_turns = 0u32;
    let mut estimated_pricing_turns = 0u32;
    let mut turns: Vec<Turn> = Vec::new();
    let mut turn_intervals: Vec<(i64, i64, Option<String>)> = Vec::new();
    let session_key_of = |e: &Ev<'_>| -> Option<&str> {
        let lookup = |id: &str| {
            session_starts
                .get_key_value(id)
                .map(|(&k, _)| k)
                .or_else(|| session_ends.get_key_value(id).map(|(&k, _)| k))
        };
        e.s("live_turn_id")
            .and_then(lookup)
            .or_else(|| e.s("turn_id").and_then(lookup))
    };
    let turn_ms_hint = |e: &Ev| {
        u64_at(e.p, "duration_ms").map(|d| d as i64).or_else(|| {
            session_key_of(e).and_then(|id| {
                session_ends
                    .get(id)
                    .map(|ends| ends.iter().map(|s| s.duration_ms).sum())
            })
        })
    };
    // The run's own turns that started before its end, and the Orchestrator's chat turns in
    // the run's project that ended inside its time (chat turns carry no run id).
    let run_project = started.e.tag("projectId");
    let mut cost_turns: Vec<&Ev> = evs
        .iter()
        .filter(|e| e.ty == "COST.TURN.RECORDED")
        .filter(|e| {
            let agent = e.s("agent_id").unwrap_or_default();
            let at = u64_at(e.p, "at_ms").map_or(e.ms, |v| v as i64);
            let ours = is_ours(Some(agent)) || is_ours(e.s("run_id"));
            let chat = agent.starts_with("orc-")
                && e.s("run_id").is_none()
                && e.e.tag("projectId") == run_project;
            if ours {
                at - turn_ms_hint(e).unwrap_or(0) < end
            } else {
                chat && at > start && at <= end
            }
        })
        .collect();
    let chat_agents: HashSet<&str> = cost_turns
        .iter()
        .filter_map(|e| e.s("agent_id"))
        .filter(|a| a.starts_with("orc-"))
        .collect();
    // Order turns chronologically; for records without an explicit `duration_ms`, bound the
    // estimated start by the matching preceding `ACT.SESSION.STARTED` and workflow `start` so
    // retries sharing a live turn stay in execution order and never jump before workflow start.
    cost_turns.sort_by_key(|e| {
        let at = u64_at(e.p, "at_ms").map_or(e.ms, |v| v as i64);
        let est_start = match u64_at(e.p, "duration_ms").map(|d| d as i64) {
            Some(d) => at - d,
            None => {
                let sess_floor = session_key_of(e)
                    .and_then(|key| session_starts.get(key))
                    .and_then(|starts| starts.iter().rfind(|s| s.seq < e.seq).map(|s| s.ms))
                    .unwrap_or(start)
                    .max(start);
                let hint = turn_ms_hint(e).unwrap_or(0);
                (at - hint).max(sess_floor)
            }
        };
        (est_start, e.seq)
    });
    // Track explicit per-attempt durations and remaining shared session budgets so retries
    // sharing one `live_turn_id` each receive only their bounded elapsed share (never doubled
    // and never extending before workflow start or a prior attempt's end).
    let mut explicit_by_session: HashMap<&str, i64> = HashMap::new();
    for e in &cost_turns {
        if let Some(d) = u64_at(e.p, "duration_ms").map(|d| d as i64) {
            if let Some(key) = session_key_of(e) {
                *explicit_by_session.entry(key).or_default() += d;
            }
        }
    }
    let mut used_starts: HashMap<&str, Vec<bool>> = session_starts
        .iter()
        .map(|(&k, v)| (k, vec![false; v.len()]))
        .collect();
    let mut used_ends: HashMap<&str, Vec<bool>> = session_ends
        .iter()
        .map(|(&k, v)| (k, vec![false; v.len()]))
        .collect();
    let mut remaining_session_ms: HashMap<&str, i64> = session_ends
        .iter()
        .map(|(&k, ends)| {
            let total: i64 = ends
                .iter()
                .filter(|s| s.attempt_id.is_none())
                .map(|s| s.duration_ms)
                .sum();
            let already = explicit_by_session.get(k).copied().unwrap_or(0);
            (k, (total - already).max(0))
        })
        .collect();
    let mut last_attempt_end: HashMap<&str, i64> = HashMap::new();
    for e in cost_turns {
        let agent_id = e.s("agent_id").unwrap_or_default();
        let at = u64_at(e.p, "at_ms").map_or(e.ms, |v| v as i64);
        let turn_id = e.s("turn_id").unwrap_or_default().to_owned();
        let sess_key = session_key_of(e);
        // Join this attempt to its own `ACT.SESSION.STARTED`: exact `attemptId` first, then the
        // latest unused session start preceding this cost record, falling back to the latest
        // preceding session start when multiple retries share a single session start. Never fall
        // forward to a later attempt's session start.
        let matched_start: Option<(i64, Option<TurnCli>)> = sess_key.and_then(|key| {
            let starts = session_starts.get(key)?;
            let used = used_starts.get_mut(key)?;
            let idx = starts
                .iter()
                .enumerate()
                .find(|(i, s)| !used[*i] && s.attempt_id == Some(turn_id.as_str()))
                .or_else(|| {
                    starts
                        .iter()
                        .enumerate()
                        .rfind(|(i, s)| !used[*i] && s.seq < e.seq)
                })
                .or_else(|| starts.iter().enumerate().rfind(|(_, s)| s.seq < e.seq))
                .or_else(|| {
                    // When a legacy `ACT.SESSION.STARTED` is keyed directly by this exact
                    // attempt's `turn_id` (not a shared `live_turn_id`), allow matching it even if
                    // replayed/appended out of sequence relative to `COST.TURN.RECORDED`.
                    (key == turn_id.as_str()).then(|| {
                        starts
                            .iter()
                            .enumerate()
                            .find(|(i, s)| !used[*i] && s.attempt_id.is_none())
                    })?
                })
                .map(|(i, _)| i)?;
            used[idx] = true;
            Some((starts[idx].ms, starts[idx].cli.clone()))
        });
        let (sess_start_ms, matched_cli) = match matched_start {
            Some((ms, cli)) => (Some(ms), cli),
            None => (None, None),
        };
        let duration = match u64_at(e.p, "duration_ms").map(|d| d as i64) {
            Some(d) => {
                if let Some(key) = sess_key {
                    last_attempt_end.insert(key, at);
                }
                d
            }
            None => {
                let mut lower_bound = start;
                if let Some(ms) = sess_start_ms {
                    lower_bound = lower_bound.max(ms);
                }
                if let Some(prev_end) = sess_key.and_then(|k| last_attempt_end.get(k).copied()) {
                    lower_bound = lower_bound.max(prev_end);
                }
                let max_possible = (at - lower_bound).max(0);
                // Check for an attempt-specific `ACT.SESSION.ENDED` first.
                let exact_end = sess_key.and_then(|key| {
                    let ends = session_ends.get(key)?;
                    let used = used_ends.get_mut(key)?;
                    let idx = ends
                        .iter()
                        .enumerate()
                        .find(|(i, s)| !used[*i] && s.attempt_id == Some(turn_id.as_str()))
                        .map(|(i, _)| i)?;
                    used[idx] = true;
                    Some(ends[idx].duration_ms)
                });
                let inferred = if let Some(d) = exact_end {
                    Some(d.min(max_possible))
                } else if let Some(key) = sess_key {
                    if let Some(rem) = remaining_session_ms.get_mut(key) {
                        if session_ends.contains_key(key) {
                            let take = (*rem).min(max_possible);
                            *rem = (*rem - take).max(0);
                            Some(take)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(key) = sess_key {
                    last_attempt_end.insert(key, at);
                }
                match inferred {
                    Some(d) => d,
                    None => {
                        no_duration += 1;
                        0
                    }
                }
            }
        };
        let t_start = at - duration;
        let chat = agent_id.starts_with("orc-");
        if chat {
            chat_turns += 1;
        }
        let prompt_sections = if chat {
            prompt_sections_at(&evs, run_project, t_start)
        } else {
            None
        };
        let finish = finishes.get(turn_id.as_str()).copied();
        let role_ev = finish.and_then(|f| {
            evs.iter().find(|r| {
                r.seq > f.seq
                    && r.ty == "PROVIDER_RUN.ROLE.RESOLVED"
                    && r.s("workflowId") == f.s("workflowId")
                    && r.s("accountId") == f.s("accountId")
            })
        });
        // The step's inputs: join by exact `live_turn_id` first (so retries of the same live turn
        // share its inputs cleanly without stealing anything). For legacy events recorded without
        // `live_turn_id`, match only unused legacy inputs recorded BEFORE this turn's cost event
        // (`inp.seq < e.seq`) within the start clock-skew window — never consume a later step's
        // input event.
        let input = if chat {
            None
        } else {
            let by_live = e.s("live_turn_id").and_then(|ltid| {
                inputs
                    .iter()
                    .enumerate()
                    .rfind(|(_, inp)| inp.s("live_turn_id") == Some(ltid))
                    .map(|(i, _)| i)
            });
            let pick = by_live.or_else(|| {
                inputs
                    .iter()
                    .enumerate()
                    .rfind(|(i, inp)| {
                        !inputs_used[*i]
                            && inp.s("live_turn_id").is_none()
                            && inp.seq < e.seq
                            && inp.ms <= t_start + INPUTS_AFTER_START_MS
                    })
                    .map(|(i, _)| i)
            });
            if let Some(i) = pick {
                inputs_used[i] = true;
            }
            pick.map(|i| inputs[i])
        };
        // A record with the turn's trace (`live_turn_id`) names its own stage, step, sub-thread
        // and routing; older records are joined to the inputs and the provider events instead.
        let traced = e.p.get("live_turn_id").is_some();
        let stage = e
            .s("stage_id")
            .or_else(|| input.and_then(|i| i.s("stage_id")))
            .map(str::to_owned);
        let def = input.and_then(|i| i.s("definition_id"));
        let in_dev = def.is_some_and(|d| d != "adl.requirements")
            && input.is_some_and(|i| i.s("run_id").is_some_and(|r| dev_runs.contains(r)));
        let in_req = def == Some("adl.requirements");
        let own_sub = e.s("sub_thread_id").and_then(|id| {
            sub_threads
                .iter()
                .find(|(i, _, _)| i == id)
                .map(|(_, t, a)| (t.clone(), a.clone()))
        });
        let sub = if own_sub.is_some() {
            own_sub
        } else if chat || in_req {
            None
        } else if in_dev {
            sub_thread_of("implement")
        } else {
            stage.as_deref().and_then(sub_thread_of)
        };
        let role = e.s("role").map(str::to_owned);
        let brain_role = str_at(e.p, "brainRole")
            .or_else(|| str_at(e.p, "brain_role"))
            .or_else(|| role_ev.and_then(|r| str_at(r.p, "brainRole")));
        let inputs_role = input.and_then(|i| i.s("role")).map(str::to_owned);
        let work_role =
            str_at(e.p, "work_role").or_else(|| role_ev.and_then(|r| str_at(r.p, "workRole")));
        let routing_role = str_at(e.p, "routing_role")
            .or_else(|| role_ev.and_then(|r| str_at(r.p, "routingRole")));
        // The inputs name either the role or (in legacy records) the work role (`chat`).
        let role_flag = match (&role, &inputs_role) {
            (Some(r), Some(i)) if r != i && work_role.as_ref() != Some(i) => {
                Some("contradicts_inputs")
            }
            // An older coding run's record carries the provider routing role (`planner` for
            // every step that does not edit files), not the step's own role.
            (Some(r), _) if !traced && in_dev && r == "planner" => Some("routing_role"),
            _ => None,
        };
        let fell_back = if traced {
            Some(e.p.get("rank_position").is_some())
        } else {
            role_ev
                .and_then(|r| r.p.get("fellBack"))
                .and_then(Value::as_bool)
        };
        let fallback_reason = match str_at(e.p, "fallback_reason") {
            Some(why) => Some(why),
            None if fell_back == Some(true) => fallback_reason(&evs, finish, role_ev, t_start),
            None => None,
        };
        let model_source = str_at(e.p, "model_source");
        let tokens = e.p.get("tokens").map_or(Tokens::default(), |t| Tokens {
            input: u64_at(t, "input"),
            cache_read: u64_at(t, "cache_read"),
            cache_write: u64_at(t, "cache_write"),
            output: u64_at(t, "output"),
        });
        let phase_idx = phase_at(&phases, t_start.max(start));
        let step = phases[phase_idx]
            .steps
            .iter()
            .find(|s| t_start >= s.started_at_ms && t_start < s.ended_at_ms)
            .map(|s| s.id.clone());
        let step = str_at(e.p, "step_id")
            .or_else(|| str_at(e.p, "stage"))
            .or(step)
            .or_else(|| (in_req || in_dev).then(|| stage.clone()).flatten());
        let cli = matched_cli;
        phases[phase_idx].turns += 1;
        turns.push(Turn {
            index: turns.len() as u32 + 1,
            turn_id,
            phase: phases[phase_idx].id.clone(),
            step,
            sub_thread: sub.as_ref().map(|(t, _)| t.clone()),
            agent: if chat {
                Some("orchestrator".into())
            } else {
                sub.map(|(_, a)| a)
            },
            role,
            brain_role,
            work_role,
            routing_role,
            inputs_role,
            role_flag,
            account: str_at(e.p, "account_id"),
            provider: role_ev
                .and_then(|r| str_at(r.p, "provider"))
                .or_else(|| str_at(e.p, "provider")),
            requested_model: str_at(e.p, "requested_model")
                .or_else(|| finish.and_then(|f| str_at(f.p, "model")))
                .or_else(|| {
                    (model_source.as_deref() == Some("selected"))
                        .then(|| str_at(e.p, "model"))
                        .flatten()
                }),
            // Only what the tool reported: the provider run's `actualModel` copies the same
            // resolved model, so it is no better than the record's source.
            actual_model: (model_source.as_deref() == Some("reported"))
                .then(|| str_at(e.p, "model"))
                .flatten(),
            model_source,
            cli,
            resumed: if traced {
                Some(e.p.get("resumed").and_then(Value::as_bool) == Some(true))
            } else {
                finish
                    .and_then(|f| f.p.get("resumedNativeThread"))
                    .and_then(Value::as_bool)
            },
            fell_back,
            fallback_reason,
            tokens,
            cost_usd: {
                let provider_cost = str_at(e.p, "provider_reported_cost_usd");
                let equiv_cost = str_at(e.p, "equivalent_cost_usd");
                provider_cost.or(equiv_cost)
            },
            cost_basis: {
                let basis = str_at(e.p, "cost_basis");
                if basis.as_deref() == Some("estimated") {
                    estimated_pricing_turns += 1;
                }
                basis
            },
            cost_source: str_at(e.p, "costSource").or_else(|| str_at(e.p, "cost_source")),
            incomplete_pricing: {
                let has_provider_cost = str_at(e.p, "provider_reported_cost_usd").is_some();
                let notes_incomplete =
                    e.p.get("cost_notes")
                        .and_then(Value::as_array)
                        .is_some_and(|arr| {
                            arr.iter().any(|v| {
                                matches!(v.as_str(), Some("incomplete_pricing" | "price_unknown"))
                            })
                        });
                let incomplete = !has_provider_cost && notes_incomplete;
                if incomplete {
                    incomplete_pricing_turns += 1;
                }
                incomplete
            },
            started_at_ms: t_start,
            ms: duration,
            repair: None,
            prompt_sections,
        });
        turn_intervals.push((t_start, at, stage));
    }
    if chat_turns > 0 {
        notes.push(Note {
            code: "chat_turns_in_window",
            detail: format!(
                "{chat_turns} Orchestrator chat turn(s) inside the run's time are counted as the \
                 run's: chat turns carry no run id"
            ),
        });
    }
    if no_duration > 0 {
        notes.push(Note {
            code: "turn_without_duration",
            detail: format!("{no_duration} turn(s) recorded no duration and count as zero"),
        });
    }
    if incomplete_pricing_turns > 0 {
        notes.push(Note {
            code: "incomplete_pricing",
            detail: format!(
                "{incomplete_pricing_turns} turn(s) had incomplete pricing (missing rates for one \
                 or more contributing models)"
            ),
        });
    } else if estimated_pricing_turns > 0 {
        notes.push(Note {
            code: "estimated_pricing",
            detail: format!(
                "{estimated_pricing_turns} turn(s) used estimated pricing (not a plain list price)"
            ),
        });
    }

    // Repair rounds: the first turn of the stage at or after each repair request.
    let mut delays: Vec<Delay> = Vec::new();
    let mut repair_spans: Vec<(i64, i64)> = Vec::new();
    let mut spanned: HashSet<usize> = HashSet::new();
    for e in evs
        .iter()
        .filter(|e| e.ty == "WORKFLOW.LIFECYCLE.REPAIR_REQUESTED" && e.s("workflow_id") == Some(wf))
    {
        let stage = e.s("stage_id").unwrap_or_default();
        let codes: BTreeSet<&str> =
            e.p.get("violation_codes")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
        let cause = codes.into_iter().collect::<Vec<_>>().join(", ");
        // With `WORKFLOW.LIFECYCLE.REPAIR_ENDED` the round is the whole span from request to
        // end; without it, the first turn of the stage after the request.
        let round = e.p.get("round");
        let ended = evs.iter().find(|x| {
            x.seq > e.seq
                && x.ty == "WORKFLOW.LIFECYCLE.REPAIR_ENDED"
                && x.s("workflow_id") == Some(wf)
                && x.s("stage_id") == Some(stage)
                && (round.is_none() || x.p.get("round").is_none() || x.p.get("round") == round)
        });
        if let Some(x) = ended {
            let outcome = x.s("outcome").unwrap_or("ended");
            repair_spans.push((e.ms, x.ms));
            delays.push(Delay {
                kind: "repair",
                phase: phases[phase_at(&phases, e.ms.max(start))].id.clone(),
                step: str_at(x.p, "step_id"),
                started_at_ms: e.ms,
                ms: (x.ms - e.ms).max(0),
                cause: format!("{cause} ({outcome})"),
                answered_by: None,
            });
            for i in 0..turns.len() {
                let (a, _, _) = turn_intervals[i];
                if turns[i].repair.is_none() && a >= e.ms && a < x.ms {
                    turns[i].repair = Some(cause.clone());
                    spanned.insert(i);
                }
            }
        } else if let Some(i) = (0..turns.len()).find(|&i| {
            turns[i].repair.is_none()
                && turn_intervals[i].2.as_deref() == Some(stage)
                && turns[i].started_at_ms + INPUTS_AFTER_START_MS >= e.ms
        }) {
            turns[i].repair = Some(cause);
        }
    }
    // A requirements write sent back: the turn of the step that writes again is a repair,
    // caused by the step's closed code.
    if let Some(run) = req_run.as_deref() {
        for e in evs
            .iter()
            .filter(|e| e.ty == "REQUIREMENTS.RUN.STEPPED" && e.s("runId") == Some(run))
        {
            let (Some(code), Some(seq)) =
                (e.s("sentBack"), e.p.get("stepSeq").and_then(Value::as_u64))
            else {
                continue;
            };
            let step = format!("{}-{seq}", e.s("stage").unwrap_or("write"));
            if let Some(t) = turns
                .iter_mut()
                .find(|t| t.repair.is_none() && t.step.as_deref() == Some(step.as_str()))
            {
                t.repair = Some(format!("requirements sent back: {}", clip(code)));
            }
        }
    }
    // A failed `workflow.start` for the request: the next chat turn is the retry.
    if let Some(msg) = trigger {
        for e in evs.iter().filter(|e| {
            e.ty == "ORC.TOOL.FAILED"
                && e.s("messageId") == Some(msg)
                && e.s("tool") == Some("workflow.start")
        }) {
            if let Some(i) = (0..turns.len()).find(|&i| {
                turns[i].repair.is_none()
                    && turns[i].agent.as_deref() == Some("orchestrator")
                    && turns[i].started_at_ms + INPUTS_AFTER_START_MS >= e.ms
            }) {
                // The event's closed code only: its `reason` is free text.
                turns[i].repair = Some(match e.s("code") {
                    Some(code) => format!("workflow.start failed: {}", clip(code)),
                    None => "workflow.start failed".to_owned(),
                });
            }
        }
    }

    let mut intervals: Vec<Interval> = repair_spans
        .into_iter()
        .map(|(start, end)| Interval {
            start,
            end,
            cat: Cat::Repair,
        })
        .collect();
    for (i, (t, (s, e, _))) in turns.iter().zip(&turn_intervals).enumerate() {
        let cat = if t.repair.is_some() {
            Cat::Repair
        } else {
            Cat::Agent
        };
        intervals.push(Interval {
            start: *s,
            end: *e,
            cat,
        });
        if let Some(cause) = t.repair.as_ref().filter(|_| !spanned.contains(&i)) {
            delays.push(Delay {
                kind: if t.agent.as_deref() == Some("orchestrator") {
                    "retry"
                } else {
                    "repair"
                },
                phase: t.phase.clone(),
                step: t.step.clone(),
                started_at_ms: *s,
                ms: e - s,
                cause: cause.clone(),
                answered_by: None,
            });
        }
    }

    // ── tools ──
    let turn_ids: HashSet<&str> = turns.iter().map(|t| t.turn_id.as_str()).collect();
    let mut tool_starts: HashMap<(&str, &str), i64> = HashMap::new();
    let mut tool_events = 0u32;
    let mut streamed: Vec<(&str, Interval)> = Vec::new();
    let mut act_turns: HashSet<&str> = HashSet::new();
    let mut streamed_starts: HashMap<(&str, &str), i64> = HashMap::new();
    let mut streamed_events = 0u32;
    for e in &evs {
        if e.ty == "PROVIDER_RUN.TURN.STREAMED" {
            // A chat turn's stream carries the chat's id; it counts while it falls in the run.
            let wf_id = e.s("workflowId");
            let chat =
                wf_id.is_some_and(|w| chat_agents.contains(w)) && e.ms >= start && e.ms <= end;
            if !(is_ours(wf_id) || chat) {
                continue;
            }
            let inner = e.p.get("event");
            let kind = inner.and_then(|i| i.get("type")).and_then(Value::as_str);
            let call = inner.and_then(|i| i.get("call_id")).and_then(Value::as_str);
            let (Some(turn), Some(call)) = (e.s("turnId"), call) else {
                continue;
            };
            match kind {
                Some("tool_call_started") => {
                    streamed_events += 1;
                    streamed_starts.insert((turn, call), e.ms);
                }
                Some("tool_call_completed") => {
                    streamed_events += 1;
                    if let Some(from) = streamed_starts.remove(&(turn, call)) {
                        streamed.push((
                            turn,
                            Interval {
                                start: from,
                                end: e.ms,
                                cat: Cat::Tool,
                            },
                        ));
                    }
                }
                _ => {}
            }
            continue;
        }
        let ours =
            is_ours(e.s("workflowId")) || e.s("turnId").is_some_and(|t| turn_ids.contains(t));
        if !ours {
            continue;
        }
        if e.ty.starts_with("ACT.TOOL.") {
            if let Some(turn) = e.s("turnId") {
                act_turns.insert(turn);
            }
        }
        match e.ty {
            "ACT.TOOL.STARTED" => {
                tool_events += 1;
                if let (Some(turn), Some(call)) = (e.s("turnId"), e.s("toolCallId")) {
                    tool_starts.insert((turn, call), e.ms);
                }
            }
            "ACT.TOOL.COMPLETED" => {
                tool_events += 1;
                let key = e.s("turnId").zip(e.s("toolCallId"));
                let from = key
                    .and_then(|k| tool_starts.remove(&k))
                    .or_else(|| u64_at(e.p, "durationMs").map(|d| e.ms - d as i64));
                if let Some(from) = from {
                    intervals.push(Interval {
                        start: from,
                        end: e.ms,
                        cat: Cat::Tool,
                    });
                }
            }
            _ => {}
        }
    }
    // The act events and the streamed turn events record the same calls: a turn with act
    // events is timed by them, any other turn by its stream, so no call is counted twice.
    intervals.extend(
        streamed
            .into_iter()
            .filter(|(turn, _)| !act_turns.contains(turn))
            .map(|(_, iv)| iv),
    );
    let open_calls = tool_starts.len()
        + streamed_starts
            .keys()
            .filter(|(turn, _)| !act_turns.contains(turn))
            .count();
    if open_calls > 0 {
        notes.push(Note {
            code: "unpaired_tool_call",
            detail: format!(
                "{open_calls} tool call(s) have no recorded completion: their time stays in the \
                 turn's agent time"
            ),
        });
    }
    let tools_separable = tool_events > 0 || streamed_events > 0;
    if !tools_separable {
        notes.push(Note {
            code: "no_tool_events",
            detail: "no tool call events: tool time is inside the turns' agent time".into(),
        });
    }

    // ── waits ──
    let mut answers: Vec<Answer> = Vec::new();
    let mut person = PersonSplit::default();
    let mut unpaired = 0u32;
    let mut wait = |intervals: &mut Vec<Interval>,
                    delays: &mut Vec<Delay>,
                    answers: &mut Vec<Answer>,
                    kind: &'static str,
                    subject: String,
                    from: i64,
                    to: i64,
                    by: String| {
        let ms = (to - from).max(0);
        let phase = phases[phase_at(&phases, from.max(start))].id.clone();
        if by == "person" {
            if kind == "tool_approval" {
                person.tool_approvals += 1;
                person.tool_approval_ms += ms;
            } else if kind == "paused" {
                person.pauses += 1;
                person.pause_ms += ms;
            } else if kind == "reply" {
                person.replies += 1;
                person.reply_ms += ms;
            } else {
                person.cards += 1;
                person.card_ms += ms;
            }
            intervals.push(Interval {
                start: from,
                end: to,
                cat: Cat::Person,
            });
            delays.push(Delay {
                kind,
                phase: phase.clone(),
                step: None,
                started_at_ms: from,
                ms,
                cause: subject.clone(),
                answered_by: Some(by.clone()),
            });
        }
        answers.push(Answer {
            kind,
            subject,
            phase,
            answered_by: by,
            asked_at_ms: from,
            wait_ms: ms,
        });
    };
    // Tool approvals. The streamed turn events pair each ask with its answer by request id
    // (`approval_requested` / `approval_resolved`); the audits name the action and why it was
    // asked. Without streamed asks, an escalated audit is answered by the next audit for the
    // same request id or, without one, the same action.
    let mut audit_waits: Vec<(String, i64, i64, String)> = Vec::new();
    let mut escalations: Vec<(i64, String)> = Vec::new();
    let mut asked: HashMap<(String, String), Vec<(i64, String)>> = HashMap::new();
    let mut auto_allowed: Vec<(i64, u32)> = Vec::new();
    let mut orchestrator_answered: Vec<i64> = Vec::new();
    let mut llm_judged: Vec<i64> = Vec::new();
    let mut llm_judge_waits: Vec<(i64, u64)> = Vec::new();
    let mut slow_auto: Vec<i64> = Vec::new();
    // `DECISION.APPROVAL.REQUESTED`: when the person was asked, by request id. It can come
    // before the escalated audit; the earlier one starts the wait.
    let mut requested: HashMap<&str, (i64, String)> = evs
        .iter()
        .filter(|e| e.ty == "DECISION.APPROVAL.REQUESTED" && is_ours(e.e.tag("workflowId")))
        .filter_map(|e| {
            let action = e.s("actionId").unwrap_or("unknown");
            let level = e.s("level").unwrap_or("asked");
            Some((e.s("requestId")?, (e.ms, format!("{action}: {level}"))))
        })
        .collect();
    for e in evs
        .iter()
        .filter(|e| e.ty == "DECISION.AUDIT.MADE" && e.s("decisionKind") == Some("tool_approval"))
        .filter(|e| is_ours(e.s("runId")))
    {
        let action = e.s("actionId").unwrap_or("unknown").to_owned();
        // The request id names the ask when recorded (an ask can be answered under another
        // action id); without one, the action does.
        let key = match e.s("requestId") {
            Some(r) => (String::new(), r.to_owned()),
            None => (action.clone(), String::new()),
        };
        if let Some(waited) =
            e.p.pointer("/routing/judge/delayMs")
                .and_then(Value::as_u64)
        {
            llm_judge_waits.push((e.ms, waited));
        }
        let escalated = e.p.get("escalate").and_then(Value::as_bool) == Some(true);
        if escalated {
            let why = e.s("reason").or(e.s("reasonCode")).unwrap_or("asked");
            escalations.push((e.ms, format!("{action}: {why}")));
            asked
                .entry(key)
                .or_default()
                .push((e.ms, format!("{action}: {why}")));
            continue;
        }
        let decider = e.s("decider").unwrap_or("unknown");
        // Only automatic answers carry `delayMs`.
        if u64_at(e.p, "delayMs")
            .is_some_and(|ms| ms > tamma_decide::decision::AUTO_APPROVAL_BUDGET_MS)
        {
            slow_auto.push(e.ms);
        }
        let ask = e.s("requestId").and_then(|r| requested.remove(r));
        // Without a request id, Tamma's rules allowing another call of the same action do not
        // answer the person's pending ask.
        let can_answer = e.s("requestId").is_some() || decider != "rules";
        match asked.get_mut(&key).filter(|q| can_answer && !q.is_empty()) {
            Some(queue) => {
                let (from, subject) = queue.remove(0);
                let from = ask.map_or(from, |(at, _)| at.min(from));
                audit_waits.push((subject, from, e.ms, answerer(decider)));
            }
            None => match ask {
                Some((from, subject)) => {
                    audit_waits.push((subject, from, e.ms, answerer(decider)));
                }
                None if decider == "orchestrator" => orchestrator_answered.push(e.ms),
                None if decider == "llm_judged" => llm_judged.push(e.ms),
                None if decider == "rules" && e.s("choice") == Some("allow_once") => {
                    let n = u64_at(e.p, "count").unwrap_or(1) as u32;
                    auto_allowed.push((e.ms, n));
                }
                None => {}
            },
        }
    }
    let mut streamed_asks: HashMap<&str, (i64, Option<&str>)> = HashMap::new();
    let mut streamed_waits: Vec<(String, i64, i64, String)> = Vec::new();
    let mut used = vec![false; escalations.len()];
    for e in evs.iter().filter(|e| e.ty == "PROVIDER_RUN.TURN.STREAMED") {
        let wf_id = e.s("workflowId");
        let chat = wf_id.is_some_and(|w| chat_agents.contains(w)) && e.ms >= start && e.ms <= end;
        if !(is_ours(wf_id) || chat) {
            continue;
        }
        let Some(inner) = e.p.get("event") else {
            continue;
        };
        let field = |k: &str| inner.get(k).and_then(Value::as_str);
        let Some(id) = field("request_id") else {
            continue;
        };
        match field("type") {
            Some("approval_requested") => {
                streamed_asks.insert(id, (e.ms, field("tool_name")));
            }
            Some("approval_resolved") => {
                let Some((from, tool)) = streamed_asks.remove(id) else {
                    continue;
                };
                // The escalated audit made with the ask (the same instant, give or take).
                let audit = (0..escalations.len())
                    .filter(|&i| !used[i] && (escalations[i].0 - from).abs() <= ASK_AUDIT_MS)
                    .min_by_key(|&i| (escalations[i].0 - from).abs());
                let subject = match audit {
                    Some(i) => {
                        used[i] = true;
                        escalations[i].1.clone()
                    }
                    None => format!("{}: asked", tool.unwrap_or("tool")),
                };
                let by = match field("cause") {
                    Some("operator") | None => "person".to_owned(),
                    Some(other) => answerer(other),
                };
                streamed_waits.push((subject, from, e.ms, by));
            }
            _ => {}
        }
    }
    let approvals = if streamed_waits.is_empty() && streamed_asks.is_empty() {
        unpaired += asked.values().map(|q| q.len() as u32).sum::<u32>() + requested.len() as u32;
        audit_waits
    } else {
        unpaired += streamed_asks.len() as u32;
        streamed_waits
    };
    for (subject, from, to, by) in approvals {
        wait(
            &mut intervals,
            &mut delays,
            &mut answers,
            "tool_approval",
            subject,
            from,
            to,
            by,
        );
    }
    // Questions in the requirements run and in coding or debugging runs.
    let mut open_runs: HashMap<String, (i64, String)> = HashMap::new();
    for e in &evs {
        let (asked_ty, answered_ty) = match e.ty {
            "REQUIREMENTS.RUN.WAITING" | "REQUIREMENTS.RUN.ANSWERED" => {
                ("REQUIREMENTS.RUN.WAITING", "REQUIREMENTS.RUN.ANSWERED")
            }
            "DEVRUN.RUN.WAITING" | "DEVRUN.RUN.ANSWERED" => {
                ("DEVRUN.RUN.WAITING", "DEVRUN.RUN.ANSWERED")
            }
            _ => continue,
        };
        let Some(run) = e.s("runId").filter(|r| is_ours(Some(r))) else {
            continue;
        };
        if e.ty == asked_ty {
            let kind = e.s("kind").unwrap_or("question");
            let subject = match u64_at(e.p, "questions").filter(|n| *n > 0) {
                Some(n) => format!("{kind}: {n} question(s)"),
                None => kind.to_owned(),
            };
            unpaired += u32::from(open_runs.insert(run.to_owned(), (e.ms, subject)).is_some());
        } else if e.ty == answered_ty {
            if let Some((from, subject)) = open_runs.remove(run) {
                let by = answerer(e.s("answeredBy").unwrap_or("unknown"));
                wait(
                    &mut intervals,
                    &mut delays,
                    &mut answers,
                    "question",
                    subject,
                    from,
                    e.ms,
                    by,
                );
            }
        }
    }
    unpaired += open_runs.len() as u32;
    // Gates and cards: a bookmark opened, then consumed.
    let gate_titles: HashMap<&str, (&str, &str)> = evs
        .iter()
        .filter(|e| e.ty == "TASK.GATE.OPENED")
        .filter_map(|e| {
            Some((
                e.s("bookmark_id")?,
                (e.s("kind").unwrap_or("gate"), e.s("title").unwrap_or("")),
            ))
        })
        .collect();
    let self_accepted: HashSet<&str> = evs
        .iter()
        .filter(|e| e.ty == "ORC.ACCEPTANCE.ROUTED" && e.s("decision") == Some("self_accept"))
        .filter_map(|e| e.s("bookmarkId"))
        .collect();
    // A project's own card (the test command card) is the run's when the run waited on it.
    let waited_on: HashSet<&str> = evs
        .iter()
        .filter(|e| e.ty == "WORKFLOW.RUN.WAITING" && e.s("workflow_id") == Some(wf))
        .filter_map(|e| e.s("bookmark_id"))
        .collect();
    let mut open_marks: HashMap<&str, (i64, &str)> = HashMap::new();
    for e in &evs {
        let Some(id) = e.s("bookmark_id") else {
            continue;
        };
        if e.s("workflow_id") != Some(wf) && !waited_on.contains(id) {
            continue;
        }
        match e.ty {
            "WORKFLOW.BOOKMARK.OPENED" => {
                open_marks.insert(id, (e.ms, e.s("gate").unwrap_or("gate")));
            }
            "WORKFLOW.BOOKMARK.CONSUMED" => {
                let Some((from, gate)) = open_marks.remove(id) else {
                    continue;
                };
                let consumer = e
                    .s("answered_by")
                    .or(e.s("consumed_by"))
                    .unwrap_or("unknown");
                let mut by = answerer(consumer);
                if by == "orchestrator" && self_accepted.contains(id) {
                    by = "rules".into();
                }
                let (kind, subject) = match gate_titles.get(id) {
                    Some((k, "")) => ("card", (*k).to_owned()),
                    Some((k, title)) => ("card", format!("{k}: {title}")),
                    None if gate == "accept" => ("acceptance", "accept".to_owned()),
                    None => ("gate", gate.to_owned()),
                };
                wait(
                    &mut intervals,
                    &mut delays,
                    &mut answers,
                    kind,
                    subject,
                    from,
                    e.ms,
                    by,
                );
            }
            _ => {}
        }
    }
    unpaired += open_marks.len() as u32;
    // The person's replies in the request thread: from the end of the last turn since the
    // message before each reply to that reply.
    // A reply sent while a turn still runs, or the moment it ends, waits on nothing.
    let thread: Vec<i64> = req
        .iter()
        .flat_map(|r| &r.thread)
        .filter_map(|m| parse_ms(&m.recorded_at))
        .collect();
    for pair in thread.windows(2) {
        let (before, to) = (pair[0], pair[1]);
        if turn_intervals.iter().any(|(a, e, _)| *a < to && to < *e) {
            continue;
        }
        let from = turn_intervals
            .iter()
            .map(|(_, e, _)| *e)
            .filter(|e| (before..=to).contains(e))
            .max();
        if let Some(from) = from.filter(|f| *f < to) {
            wait(
                &mut intervals,
                &mut delays,
                &mut answers,
                "reply",
                "request thread".to_owned(),
                from,
                to,
                "person".to_owned(),
            );
        }
    }
    if let Some((from, to, subject)) = start_card {
        wait(
            &mut intervals,
            &mut delays,
            &mut answers,
            "card",
            subject,
            from,
            to,
            "person".to_owned(),
        );
    }
    // Pauses: the run ended, then was resumed. Waiting on the person when the person resumed
    // it; otherwise the pause is listed and its time stays with the gap it falls in.
    for (from, to, status, by) in pauses {
        let cause = format!("{status} until resumed");
        if by != "person" {
            delays.push(Delay {
                kind: "paused",
                phase: phases[phase_at(&phases, from.max(start))].id.clone(),
                step: None,
                started_at_ms: from,
                ms: (to - from).max(0),
                cause: cause.clone(),
                answered_by: Some(by.clone()),
            });
        }
        wait(
            &mut intervals,
            &mut delays,
            &mut answers,
            "paused",
            cause,
            from,
            to,
            by,
        );
    }
    if unpaired > 0 {
        notes.push(Note {
            code: "unpaired_wait",
            detail: format!(
                "{unpaired} wait(s) have no recorded answer: their time is not counted as waiting"
            ),
        });
    }
    for (ms, n) in auto_allowed {
        let i = phase_at(&phases, ms.max(start));
        phases[i].auto_allowed_tool_calls += n;
    }
    for ms in orchestrator_answered {
        let i = phase_at(&phases, ms.max(start));
        phases[i].orchestrator_answered_tool_calls += 1;
    }
    for ms in llm_judged {
        let i = phase_at(&phases, ms.max(start));
        phases[i].llm_judged_tool_calls += 1;
    }
    for (ms, waited) in llm_judge_waits {
        let i = phase_at(&phases, ms.max(start));
        phases[i].llm_judge_ms = phases[i].llm_judge_ms.saturating_add(waited);
    }
    for ms in slow_auto {
        let i = phase_at(&phases, ms.max(start));
        phases[i].slow_auto_approvals += 1;
    }

    // ── sweep ──
    // Elementary segments between every boundary; each goes to its best active interval.
    let mut cuts: Vec<i64> = vec![start, end];
    for iv in &intervals {
        cuts.push(iv.start.clamp(start, end));
        cuts.push(iv.end.clamp(start, end));
    }
    for p in &phases {
        cuts.push(p.started_at_ms);
        cuts.extend(p.steps.iter().map(|s| s.started_at_ms));
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut segments: Vec<(i64, i64, Option<Cat>)> = Vec::new();
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let cat = intervals
            .iter()
            .filter(|iv| iv.start <= a && iv.end >= b && iv.end > iv.start)
            .map(|iv| iv.cat)
            .min();
        segments.push((a, b, cat));
    }
    // Gap runs: Tamma's own events inside a run make it Tamma time up to the last one.
    let markers: Vec<(i64, &str)> = evs
        .iter()
        .filter(|e| related(e) && e.ty != "COST.TURN.RECORDED")
        .map(|e| (e.ms, e.ty))
        .collect();
    let mut i = 0;
    while i < segments.len() {
        if segments[i].2.is_some() {
            i += 1;
            continue;
        }
        let mut j = i;
        while j + 1 < segments.len() && segments[j + 1].2.is_none() {
            j += 1;
        }
        let (a, b) = (segments[i].0, segments[j].1);
        let inside: Vec<&(i64, &str)> = markers.iter().filter(|(t, _)| *t > a && *t <= b).collect();
        let last = inside.iter().map(|(t, _)| *t).max().unwrap_or(a);
        for seg in &mut segments[i..=j] {
            seg.2 = Some(if seg.1 <= last {
                Cat::Tamma
            } else {
                Cat::Unexplained
            });
        }
        // A segment straddling `last` is split.
        if let Some(k) = (i..=j).find(|&k| segments[k].0 < last && segments[k].1 > last) {
            let (sa, sb, _) = segments[k];
            segments[k] = (sa, last, Some(Cat::Tamma));
            segments.insert(k + 1, (last, sb, Some(Cat::Unexplained)));
            j += 1;
        }
        let phase = phases[phase_at(&phases, a)].id.clone();
        if last - a >= DELAY_LINE_MIN_MS {
            let mut kinds: Vec<&str> = Vec::new();
            for (_, ty) in &inside {
                if !kinds.contains(ty) {
                    kinds.push(ty);
                }
            }
            delays.push(Delay {
                kind: "tamma",
                phase: phase.clone(),
                step: None,
                started_at_ms: a,
                ms: last - a,
                cause: kinds.join(", "),
                answered_by: None,
            });
        }
        if b - last >= DELAY_LINE_MIN_MS {
            delays.push(Delay {
                kind: "unexplained",
                phase,
                step: None,
                started_at_ms: last,
                ms: b - last,
                cause: "no_event".into(),
                answered_by: None,
            });
        }
        i = j + 1;
    }
    let mut buckets = Buckets::default();
    for (a, b, cat) in &segments {
        let Some(cat) = cat else { continue };
        let pi = phase_at(&phases, *a);
        let p = &mut phases[pi];
        p.buckets.add(*cat, b - a);
        if let Some(s) = p
            .steps
            .iter_mut()
            .find(|s| *a >= s.started_at_ms && *a < s.ended_at_ms)
        {
            s.buckets.add(*cat, b - a);
        }
    }
    for p in &phases {
        buckets.sum(&p.buckets);
    }
    // Delays: the step each one started in.
    for d in &mut delays {
        if d.step.is_none() {
            d.step = phases
                .iter()
                .find(|p| p.id == d.phase)
                .and_then(|p| {
                    p.steps.iter().find(|s| {
                        d.started_at_ms >= s.started_at_ms && d.started_at_ms < s.ended_at_ms
                    })
                })
                .map(|s| s.id.clone());
        }
    }
    // The reply stays bounded: the longest rows of each list, in time order, with a count of
    // those left out. The buckets above still count everything.
    let mut mutations: Vec<Mutation> = evs
        .iter()
        .filter(|e| e.ty == "WORKFLOW.EXACT_STRING.MUTATED" && related(e))
        .map(|e| Mutation {
            recorded_at_ms: e.ms,
            origin: clip(e.s("origin").unwrap_or_default()),
            occurrence: u64_at(e.p, "occurrence").unwrap_or_default(),
            point: clip(e.s("point").unwrap_or_default()),
            caught: e.p["caught"] == true,
            failed_tests: u64_at(e.p, "failed_tests").unwrap_or_default(),
            ms: u64_at(e.p, "duration_ms")
                .and_then(|d| i64::try_from(d).ok())
                .unwrap_or_default(),
        })
        .collect();
    let mut truncated = Truncated {
        turns: keep_longest(&mut turns, MAX_ROWS, |t| t.ms, |t| t.started_at_ms),
        delays: keep_longest(&mut delays, MAX_ROWS, |d| d.ms, |d| d.started_at_ms),
        answers: keep_longest(&mut answers, MAX_ROWS, |a| a.wait_ms, |a| a.asked_at_ms),
        mutations: keep_longest(&mut mutations, MAX_ROWS, |m| m.ms, |m| m.recorded_at_ms),
        steps: 0,
    };
    for p in &mut phases {
        truncated.steps +=
            keep_longest(&mut p.steps, MAX_STEPS, |s| s.wall_ms, |s| s.started_at_ms);
    }
    let left_out = truncated.turns
        + truncated.delays
        + truncated.answers
        + truncated.mutations
        + truncated.steps;
    if left_out > 0 {
        notes.push(Note {
            code: "truncated",
            detail: format!(
                "{left_out} row(s) left out to keep the reply small (the shortest ones); the \
                 totals count them"
            ),
        });
    }

    Some(RunTiming {
        workflow_id: wf.to_owned(),
        definition_id,
        status,
        started_at_ms: start,
        start_source,
        ended_at_ms: end,
        end_source,
        wall_ms: end - start,
        buckets,
        person,
        tools_separable,
        phases,
        delays,
        turns,
        answers,
        mutations,
        truncated,
        notes,
    })
}

/// Keeps the `max` longest items of `v` (by `len`), in `order`; returns how many it dropped.
fn keep_longest<T>(
    v: &mut Vec<T>,
    max: usize,
    len: impl Fn(&T) -> i64,
    order: impl Fn(&T) -> i64,
) -> u32 {
    let dropped = v.len().saturating_sub(max);
    if dropped > 0 {
        v.sort_by_key(|x| std::cmp::Reverse(len(x)));
        v.truncate(max);
    }
    v.sort_by_key(|x| order(x));
    dropped as u32
}

/// The phase holding `ms`: the first that ends after it, else the last.
fn phase_at(phases: &[Phase], ms: i64) -> usize {
    phases
        .iter()
        .position(|p| ms < p.ended_at_ms)
        .unwrap_or(phases.len().saturating_sub(1))
}

/// Why a turn fell back: the accounts ranked before the one that ran it, and why each was
/// passed over, from the last account selection before the turn.
fn fallback_reason(
    evs: &[Ev],
    finish: Option<&Ev>,
    role: Option<&Ev>,
    turn_start: i64,
) -> Option<String> {
    let wf = finish.and_then(|f| f.s("workflowId"))?;
    let rank = role.and_then(|r| u64_at(r.p, "rankPosition")).unwrap_or(0);
    let select = evs
        .iter()
        .filter(|e| e.ty == "PROVIDER_FAILOVER.SELECT.SUCCEEDED" && e.ms <= turn_start)
        .rfind(|e| e.e.tag("workflowId") == Some(wf) || e.s("workflowId") == Some(wf))?;
    let reasons: Vec<String> = select
        .p
        .get("decisions")
        .and_then(Value::as_array)?
        .iter()
        .filter(|d| u64_at(d, "position").is_some_and(|p| p < rank))
        .map(|d| {
            let who = d.get("instance_id").and_then(Value::as_str).unwrap_or("?");
            let why: Vec<&str> = d
                .get("exclusions")
                .and_then(Value::as_array)
                .map(|x| {
                    x.iter()
                        .filter_map(|x| x.get("reason").and_then(Value::as_str))
                        .collect()
                })
                .unwrap_or_default();
            if why.is_empty() {
                format!("{who}: not chosen")
            } else {
                format!("{who}: {}", why.join(", "))
            }
        })
        .collect();
    (!reasons.is_empty()).then(|| reasons.join("; "))
}

#[cfg(test)]
#[path = "run_timing/tests.rs"]
mod tests;
