//! The Orchestrator's routing of an agent's ask.
//!
//! An agent never asks the person directly. Every tool approval the rules do not run outright
//! comes here, and [`route`] decides, bound by rules, who answers:
//!
//! - **At or below the dial**, a read-only step's guard: the Orchestrator answers at once. It
//!   allows a write into the run's temp folder or a local run, and refuses a change to project
//!   files with a reason the agent can act on ([`RouteRule::ReadOnlyStep`]).
//! - The agent's question to the person (`agent.ask.person`: Claude's AskUserQuestion) is its
//!   own kind ([`RouteRule::AgentQuestion`], `kind: agent_question`): not a risk the rules
//!   weigh, not always-ask though its level is 101, and not unclear, which is only for asks a
//!   model judges (#587). The Orchestrator is to decide whether a person is needed
//!   (follow-up); the person answers until then.
//! - **Always-ask** actions (level 101), unknown actions and programs the command map does not
//!   know go to the person ([`RouteRule::AlwaysAsk`], `kind: always_ask`).
//! - **Above the dial**, the person answers ([`RouteRule::AboveDial`]).
//! - Any other guard below the dial (a changed project check, a policy that names the person,
//!   a revision or folder the run does not own) goes to the person
//!   ([`RouteRule::GuardNeedsPerson`]): these are policy and scope guards, which no model
//!   judges.
//!
//! Every routing records its `rule`; the two kinds above also record their `kind`, the
//! contract #587 extends. The cases above are settled here, by the rules, with no model call.
//! Remembered decisions are not consulted yet. When they are, they come after the guard rules,
//! so a remembered decision never answers an always-ask action.
use crate::approvals::ReadPolicy;
use crate::driver::ApprovalRequest;
use std::path::Path;
use tamma_decide::decision::{
    AskedBy, AuditEvent, ReasonCode, RouteKind, RouteRule, RouteTo, Routing, ALWAYS_HUMAN,
};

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

/// The agent asking the person a question ([`route`] gives it [`RouteRule::AgentQuestion`]).
pub const ASK_PERSON_ACTION: &str = "agent.ask.person";

/// Who answers `ask`, the rule that bound it, and the Orchestrator's answer when it answers.
pub fn route(ask: &Ask<'_>) -> Routing {
    let guard = ask.guard;
    let routing = |to, rule, answer| Routing {
        to,
        rule,
        guard,
        answer,
        asked_by: ask.asked_by.clone(),
        kind: match rule {
            RouteRule::AlwaysAsk => Some(RouteKind::AlwaysAsk),
            RouteRule::AgentQuestion => Some(RouteKind::AgentQuestion),
            RouteRule::ReadOnlyStep | RouteRule::AboveDial | RouteRule::GuardNeedsPerson => None,
        },
    };
    if ask.rules.action_id == ASK_PERSON_ACTION {
        return routing(RouteTo::Person, RouteRule::AgentQuestion, None);
    }
    let always_ask = ask.level >= ALWAYS_HUMAN
        || matches!(
            guard,
            ReasonCode::AlwaysHuman | ReasonCode::UnknownAction | ReasonCode::ActionMissing
        );
    if always_ask {
        return routing(RouteTo::Person, RouteRule::AlwaysAsk, None);
    }
    if ask.level > ask.rules.dial {
        return routing(RouteTo::Person, RouteRule::AboveDial, None);
    }
    if guard == ReasonCode::OutOfScope {
        if let Some(answer) = ask.policy.read_only_step_answer(ask.root, ask.req) {
            return routing(RouteTo::Orchestrator, RouteRule::ReadOnlyStep, Some(answer));
        }
    }
    routing(RouteTo::Person, RouteRule::GuardNeedsPerson, None)
}
