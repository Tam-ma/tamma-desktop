//! The Orchestrator's routing of an agent's ask.
//!
//! An agent never asks the person directly. Every tool approval the rules do not run outright
//! comes here, and [`route`] decides, bound by rules, who answers:
//!
//! - **At or below the dial**, a read-only step's guard: the Orchestrator answers at once. It
//!   allows a write into the run's temp folder or a local run, and refuses a change to project
//!   files with a reason the agent can act on ([`RouteRule::ReadOnlyStep`]).
//! - **Unclear** asks go to the Orchestrator's model ([`RouteRule::Unclear`], [`RouteTo::Judge`]):
//!   the rules escalated them only because they could not prove the act safe, not by policy.
//!   That is a tool the harness does not have, a program the command map does not know, or a
//!   level above the dial that comes only from parts the rules could not read (a file written
//!   then read or run, or a structural disqualifier such as `$(…)` naming the files a program
//!   reads, which the rules place at `fs.read.outside`).
//!   Nothing that is policy is ever unclear: a managed refusal (never an ask), turning the
//!   sandbox off (`shell.run.unsandboxed`, level 101), an always-human action (level 101), an
//!   always-ask rule, or a part whose own action is above the dial.
//!   [`crate::orchestrator_judge`] runs the judge.
//! - **Always-ask** actions (level 101) go to the person ([`RouteRule::AlwaysAsk`]).
//! - **Above the dial**, the person answers unless a remembered decision covers it
//!   ([`RouteRule::AboveDial`], [`RouteRule::Remembered`]).
//! - Any other guard below the dial (a changed project check, a policy that names the person,
//!   a revision or folder the run does not own) goes to the person
//!   ([`RouteRule::GuardNeedsPerson`]).
//!
//! [`RouteMemory`] is where a remembered decision answers before the rules do; this module
//! ships none.
use crate::approvals::ReadPolicy;
use crate::driver::ApprovalRequest;
use std::path::Path;
use tamma_decide::decision::{
    AskedBy, AuditEvent, OrchestratorAnswer, ReasonCode, RouteRule, RouteTo, Routing, ALWAYS_HUMAN,
};
use tamma_decide::matrix::{MapRejectionReason, PartDecision, ACTION_MISSING};

/// One agent ask, as the rules left it: an escalation.
#[derive(Debug)]
pub struct Ask<'a> {
    /// The turn's effective policy (dial, step flags, scratch folder, sandbox).
    pub policy: &'a ReadPolicy,
    /// The turn's run folder.
    pub root: Option<&'a Path>,
    pub req: &'a ApprovalRequest,
    /// The rules' audit for the request: its action, dial and shape.
    pub rules: &'a AuditEvent,
    /// The level of what the person would be asked. Usually the rules' level; a card that
    /// asks for something else (a local test server, `net.listen.local`) names its own.
    pub level: u8,
    /// Why the ask was escalated: the rules' reason code, or the one the ask carries.
    pub guard: ReasonCode,
    pub asked_by: AskedBy,
}

impl<'a> Ask<'a> {
    /// An ask as the rules escalated it: their level and reason code.
    pub fn from_rules(
        policy: &'a ReadPolicy,
        root: Option<&'a Path>,
        req: &'a ApprovalRequest,
        rules: &'a AuditEvent,
        asked_by: AskedBy,
    ) -> Self {
        Self {
            policy,
            root,
            req,
            rules,
            level: rules.level,
            guard: rules.reason.code(),
            asked_by,
        }
    }
}

/// Decisions remembered for a project, keyed by the normalised shape the matcher produces.
/// Asked before the rules; `None` lets the rules decide.
pub trait RouteMemory: Send + Sync {
    fn recall(&self, ask: &Ask<'_>) -> Option<OrchestratorAnswer>;
}

/// No remembered decisions.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoMemory;

impl RouteMemory for NoMemory {
    fn recall(&self, _ask: &Ask<'_>) -> Option<OrchestratorAnswer> {
        None
    }
}

/// Who answers `ask`, the rule that bound it, and the Orchestrator's answer when it answers.
/// Pure and synchronous: a clear ask is decided here, with no model call.
pub fn route(ask: &Ask<'_>, memory: &dyn RouteMemory) -> Routing {
    let guard = ask.guard;
    let routing = |to, rule, answer| Routing {
        to,
        rule,
        guard,
        answer,
        asked_by: ask.asked_by.clone(),
        judge: None,
    };
    // A tool the harness does not have, or a program the command map does not know whose
    // other parts are all within the dial: the rules have no proof either way.
    if guard == ReasonCode::UnknownAction
        || (guard == ReasonCode::ActionMissing && only_unread_parts_reach(ask))
    {
        return routing(RouteTo::Judge, RouteRule::Unclear, None);
    }
    let always_ask = ask.level >= ALWAYS_HUMAN
        || matches!(guard, ReasonCode::AlwaysHuman | ReasonCode::ActionMissing);
    if always_ask {
        return routing(RouteTo::Person, RouteRule::AlwaysAsk, None);
    }
    if let Some(answer) = memory.recall(ask) {
        return routing(RouteTo::Orchestrator, RouteRule::Remembered, Some(answer));
    }
    if ask.level > ask.rules.dial {
        // Above the dial only because of parts the rules could not read. Out of scope too, a
        // guard of its own holds it, and the person answers.
        if guard == ReasonCode::ExceedsDial && only_unread_parts_reach(ask) {
            return routing(RouteTo::Judge, RouteRule::Unclear, None);
        }
        return routing(RouteTo::Person, RouteRule::AboveDial, None);
    }
    if guard == ReasonCode::OutOfScope {
        if let Some(answer) = ask.policy.read_only_step_answer(ask.root, ask.req) {
            return routing(RouteTo::Orchestrator, RouteRule::ReadOnlyStep, Some(answer));
        }
    }
    routing(RouteTo::Person, RouteRule::GuardNeedsPerson, None)
}

/// A part the rules raised only because they could not prove it safe: a file the same line
/// writes and then runs or reads (`write_then_read`), or a structural disqualifier (a shape the
/// command map refuses to read, such as `$(…)` naming the files a program reads).
fn unproven(part: &PartDecision) -> bool {
    part.raised_by.as_deref() == Some("write_then_read")
        || part.reason.strip_prefix("map.")
            == Some(MapRejectionReason::StructuralDisqualifier.as_str())
}

/// A part the rules could not read: unproven, or a program the command map does not know.
pub(crate) fn unread(part: &PartDecision) -> bool {
    unproven(part) || part.reason == ACTION_MISSING
}

/// Whether only parts the rules could not read carry the ask's level: an unread part is at
/// that level, and every part they read is at or below the dial. Any part whose own action is
/// above the dial is policy, and the person answers.
fn only_unread_parts_reach(ask: &Ask<'_>) -> bool {
    let parts = ask.rules.shape.iter().flat_map(|s| s.parts.iter());
    let (unread, read): (Vec<_>, Vec<_>) = parts.partition(|p| unread(p));
    unread.iter().any(|p| p.level >= ask.level) && read.iter().all(|p| p.level <= ask.rules.dial)
}
