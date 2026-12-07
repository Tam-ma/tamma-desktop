//! The Orchestrator's routing of an agent's ask.
//!
//! An agent never asks the person directly. Every tool approval the rules do not run outright
//! comes here, and [`route`] decides, bound by rules, who answers:
//!
//! - **At or below the dial**, a read-only step's guard: the Orchestrator answers at once. It
//!   allows a write into the run's temp folder or a local run, and refuses a change to project
//!   files with a reason the agent can act on ([`RouteRule::ReadOnlyStep`]).
//! - **Unclear** asks go to the Orchestrator's model ([`RouteRule::Unclear`], [`RouteTo::Judge`]):
//!   the rules escalated them only because they could not read the act, not by policy.
//!   That is a tool the harness does not have, a program the command map does not know, a
//!   shell command the engine could not take apart or reduce (`unknown`, `shell.opaque`, level
//!   101), or a level above
//!   the dial that comes only from parts the rules could not read (a file written then read or
//!   run, or a structural disqualifier such as `$(…)` naming the files a program reads, which
//!   the rules place at `fs.read.outside`). The model names the actions the call performs; the
//!   engine decides by their levels.
//!   Nothing that is policy is ever unclear: a managed refusal (never an ask), a widening of
//!   the sandbox's permissions (`shell.run.unsandboxed`, level 101: Codex's permission asks;
//!   Claude's `dangerouslyDisableSandbox` is stripped and classed as its command since #601),
//!   a known always-human action (level 101), an always-ask rule, a part whose own action is
//!   above the dial, or a policy or scope guard that holds the call besides its being unread
//!   (extra grants, a changed check, a folder outside the checkout, no checkout:
//!   [`ReadPolicy::held_beyond_reading`]), which goes to the person as
//!   [`RouteRule::GuardNeedsPerson`]. The access floor is in the audit itself.
//!   [`crate::orchestrator_judge`] runs the judge.
//!   A shell call the engine could not read whole is first read command by command, with the
//!   wrappers in front taken off (`env`, `nohup`, `xargs`, `bash -c`, ...): one the engine
//!   reads above the dial itself (`ssh host ls` inside a `case`, behind `env`) is a known
//!   escalation, and goes to the person as always-ask, with no model call.
//! - **Always-ask** actions (level 101) go to the person ([`RouteRule::AlwaysAsk`]).
//! - A shell call that changes the user or the privileges anywhere (`sudo`, `doas`, `su`,
//!   `pkexec`, `runas`, `run0`, `chroot`, ...; supervisor's ruling) is held by the rules at
//!   every dial, and goes to the person as a guard, with no model call
//!   ([`RouteRule::GuardNeedsPerson`]).
//! - The agent's question to the person (`agent.ask.person`: Claude's AskUserQuestion) is not
//!   a risk the rules can weigh; it is its own kind ([`RouteRule::AgentQuestion`]), neither
//!   unclear nor always-ask, and the person answers it with no judge (supervisor's ruling). The
//!   Orchestrator is to take it first, in the main chat; until then the person is shown it.
//! - **Above the dial only for a list of every process on the machine** (`ps`, `fs.read.outside`,
//!   level 90; no other part above the dial, no other guard): the Orchestrator refuses it by
//!   rule, with how to check the agent's own server instead, and the person is never asked
//!   ([`RouteRule::HostProcessList`]; supervisor's ruling: the sandbox blocks `/bin/ps`, so an
//!   allow would only fail). A change of user (`sudo ps`) or an always-ask part beside it
//!   (`ps aux; cat ~/.ssh/id_rsa`) is decided by the rules above first.
//! - **Above the dial**, the person answers ([`RouteRule::AboveDial`]).
//! - **A soft scope guard below the dial**, and nothing else holding the call (a folder outside
//!   the checkout, a revision the run does not own, no checkout, a shell Tamma cannot split, a
//!   tool that hides its path, a read-only step's guard the rules could not answer:
//!   [`ReadPolicy::soft_scope_guard`]): the Orchestrator's model triages it
//!   ([`RouteRule::GuardTriage`], [`RouteTo::Judge`]; owner's rule: agents ask the
//!   Orchestrator, and only the Orchestrator decides a person is needed). It may refuse it with
//!   guidance for the agent, or pass it to the person; it is never offered an allow
//!   ([`crate::orchestrator_judge::triage`]).
//! - Any other guard below the dial (a changed project check, a policy that names the person,
//!   extra grants, the access floor, the spend limit, a protected dependency) is a policy or
//!   hard guard: the person answers, and the model is not asked
//!   ([`RouteRule::GuardNeedsPerson`]).
//!
//! Every ask records why it asked: a routing kind (`always_ask`, `unclear`, `unseeable_value`,
//! `agent_question`) or its rule (`above_dial`, `guard_needs_person`, `read_only_step`,
//! `host_process_list`, `guard_triage`).
//!
//! Every case but the unclear one and the soft guard is settled here, by the rules, with no
//! model call.
//! Remembered decisions are not consulted yet. When they are, they come after the guard
//! rules, so a remembered decision never answers an always-ask action or an unclear ask.
mod shell;

pub(crate) use shell::{elevates, segments, Segment};

use crate::approvals::ReadPolicy;
use crate::driver::ApprovalRequest;
use std::path::Path;
use tamma_decide::decision::{
    AskedBy, AuditEvent, OrchestratorAnswer, ReasonCode, RouteKind, RouteRule, RouteTo, Routing,
    ALWAYS_HUMAN,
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

/// The agent asking the person a question ([`RouteRule::AgentQuestion`]).
pub const ASK_PERSON_ACTION: &str = "agent.ask.person";

/// Who answers `ask`, the rule that bound it, and the Orchestrator's answer when it answers.
/// Synchronous: a clear ask is decided here by the rules, with no model call.
pub fn route(ask: &Ask<'_>) -> Routing {
    let guard = ask.guard;
    let routing = |to, rule, answer| Routing {
        to,
        rule,
        guard,
        answer,
        asked_by: ask.asked_by.clone(),
        judge: None,
        // The kinds the router tells apart by what an ask is; the other rules are the reason.
        kind: match rule {
            RouteRule::AlwaysAsk => Some(RouteKind::AlwaysAsk),
            RouteRule::Unclear => Some(RouteKind::Unclear),
            RouteRule::AgentQuestion => Some(RouteKind::AgentQuestion),
            RouteRule::AboveDial
            | RouteRule::GuardNeedsPerson
            | RouteRule::ReadOnlyStep
            | RouteRule::HostProcessList
            | RouteRule::GuardTriage => None,
        },
    };
    // The agent's question to the person: the person answers it, and the model is not asked.
    if ask.rules.action_id == ASK_PERSON_ACTION {
        return routing(RouteTo::Person, RouteRule::AgentQuestion, None);
    }
    // Changing the user or the privileges asks at every dial, and the model is not asked: the
    // rules hold it as `shell.run.elevated` (101), and the person answers.
    if is_shell(ask.req) && shell::elevates(ask.req) {
        return routing(RouteTo::Person, RouteRule::GuardNeedsPerson, None);
    }
    // Unclear to the rules: the model maps it, unless the engine reads a command in it above
    // the dial itself.
    let unclear = || {
        if known_escalation(ask) {
            routing(RouteTo::Person, RouteRule::AlwaysAsk, None)
        } else if ask.policy.held_beyond_reading(ask.root, ask.req) {
            // A policy or scope guard holds it too: the model's list could only say what the
            // call does, so the person answers.
            routing(RouteTo::Person, RouteRule::GuardNeedsPerson, None)
        } else {
            routing(RouteTo::Judge, RouteRule::Unclear, None)
        }
    };
    // A tool the harness does not have, a command the engine could not take apart, or a
    // program the command map does not know, whose other parts are all within the dial: the
    // rules cannot read it either way.
    if guard == ReasonCode::UnknownAction
        || (unreadable_shell(&ask.rules.action_id)
            && is_shell(ask.req)
            && read_parts_within_dial(ask))
        || (guard == ReasonCode::ActionMissing && only_unread_parts_reach(ask))
    {
        return unclear();
    }
    let always_ask = ask.level >= ALWAYS_HUMAN
        || matches!(guard, ReasonCode::AlwaysHuman | ReasonCode::ActionMissing);
    if always_ask {
        return routing(RouteTo::Person, RouteRule::AlwaysAsk, None);
    }
    if ask.level > ask.rules.dial {
        // Above the dial only because of parts the rules could not read. Out of scope too, a
        // guard of its own holds it, and the person answers.
        if guard == ReasonCode::ExceedsDial && only_unread_parts_reach(ask) {
            return unclear();
        }
        // Above the dial only for `ps`: refused by rule, with how to check the agent's own
        // server instead. Never the person's, and no model call.
        if guard == ReasonCode::ExceedsDial && only_host_process_list(ask) {
            return routing(
                RouteTo::Orchestrator,
                RouteRule::HostProcessList,
                Some(OrchestratorAnswer::HostProcessList),
            );
        }
        return routing(RouteTo::Person, RouteRule::AboveDial, None);
    }
    if guard == ReasonCode::OutOfScope {
        if let Some(answer) = ask.policy.read_only_step_answer(ask.root, ask.req) {
            return routing(RouteTo::Orchestrator, RouteRule::ReadOnlyStep, Some(answer));
        }
        // Only a soft scope guard holds it: the Orchestrator's model refuses it with guidance
        // or passes it to the person. It can never allow it.
        if ask.policy.soft_scope_guard(ask.root, ask.req).is_some() {
            return routing(RouteTo::Judge, RouteRule::GuardTriage, None);
        }
    }
    routing(RouteTo::Person, RouteRule::GuardNeedsPerson, None)
}

/// The program that lists every process on the machine.
const HOST_PROCESS_LIST: &str = "ps";

/// Whether a shell ask is above the dial only for `ps`: every part above the dial is `ps`
/// reading outside the run (`fs.read.outside`), at least one is, they carry the ask's level,
/// and no extra grant or changed check holds the call too.
fn only_host_process_list(ask: &Ask<'_>) -> bool {
    if !is_shell(ask.req) || ask.policy.held_by_hard_guard(ask.root, ask.req) {
        return false;
    }
    let above = ask
        .rules
        .shape
        .iter()
        .flat_map(|s| s.parts.iter())
        .filter(|p| p.level > ask.rules.dial)
        .collect::<Vec<_>>();
    !above.is_empty()
        && above.iter().all(|p| {
            p.command == HOST_PROCESS_LIST
                && p.subcommand.is_none()
                && p.action_id == "fs.read.outside"
                && !unread(p)
        })
        && above.iter().any(|p| p.level >= ask.level)
}

/// A part the rules raised only because they could not prove it safe: a file the same line
/// writes and then runs or reads (`write_then_read`), or a structural disqualifier (a shape the
/// command map refuses to read, such as `nohup`) that nothing else raised. A disqualifier the
/// engine raised for a known escalation (`sudo`, a remote host, a protected path, a secret)
/// is policy, which the person answers, never the model.
fn unproven(part: &PartDecision) -> bool {
    let disqualified = part.reason.strip_prefix("map.")
        == Some(MapRejectionReason::StructuralDisqualifier.as_str());
    part.raised_by.as_deref() == Some("write_then_read")
        || (disqualified && part.raised_by.is_none())
}

/// The action ids the engine gives shell it could not read: a command it could not take apart
/// at all (`unknown`), or an opaque structure it will not reduce to known parts (`eval`,
/// `xargs`, `sh` of a file the line wrote, `bash -c "$X"`: `shell.opaque`). The model maps
/// them from their text; one that hangs on a value it cannot see stays unmapped.
fn unreadable_shell(action_id: &str) -> bool {
    matches!(action_id, "unknown" | "shell.opaque")
}

/// A part the rules could not read: unproven, a program the command map does not know, or
/// shell the engine could not read.
pub(crate) fn unread(part: &PartDecision) -> bool {
    unproven(part) || part.reason == ACTION_MISSING || unreadable_shell(&part.action_id)
}

/// Whether `req` is a shell command, whatever the driver calls its tool. Only a shell command
/// the engine could not take apart is unclear; another tool it marks `unknown` (a read through
/// a link out of the run) is one of its own refusals to vouch, and the person answers.
pub(crate) fn is_shell(req: &ApprovalRequest) -> bool {
    match crate::tool_actions::resolve(req) {
        crate::tool_actions::ToolAction::Request(r) => {
            matches!(r.tool_name.as_str(), "Bash" | "shell")
        }
        crate::tool_actions::ToolAction::Own(_) => false,
    }
}

/// Whether every part the rules did read is at or below the dial.
fn read_parts_within_dial(ask: &Ask<'_>) -> bool {
    ask.rules
        .shape
        .iter()
        .flat_map(|s| s.parts.iter())
        .filter(|p| !unread(p))
        .all(|p| p.level <= ask.rules.dial)
}

/// Whether only parts the rules could not read carry the ask's level: an unread part is at
/// that level, and every part they read is at or below the dial. Any part whose own action is
/// above the dial is policy, and the person answers.
fn only_unread_parts_reach(ask: &Ask<'_>) -> bool {
    let mut parts = ask.rules.shape.iter().flat_map(|s| s.parts.iter());
    parts.any(|p| unread(p) && p.level >= ask.level) && read_parts_within_dial(ask)
}

/// Whether a shell call the engine could not read whole has a command in it, between its
/// separators and with its wrappers off, that the engine reads above the dial itself (`ssh
/// host ls` inside a `case` or behind `env`). The person answers, and the model is not asked.
fn known_escalation(ask: &Ask<'_>) -> bool {
    if !is_shell(ask.req) {
        return false;
    }
    let commands = segments(ask.req).into_iter().flat_map(|seg| match seg {
        Segment::Runs(commands) => commands,
        Segment::Hidden => Vec::new(),
    });
    let backquoted = shell::backquoted(ask.req);
    commands
        .collect::<std::collections::BTreeSet<_>>()
        .iter()
        .any(|command| {
            let call = ApprovalRequest {
                request_id: "route-segment".into(),
                tool_name: "Bash".into(),
                input: serde_json::json!({ "command": command }),
                tool_use_id: None,
                suggestions: None,
                tool_set: Some(crate::tool_actions::ToolSet::Claude),
            };
            let (_, audit) = ask.policy.decide_with_audit("", "", ask.root, &call);
            // The split drops quotes, so a command the shell accepts whole may not parse on its
            // own (`ssh host 'echo >'`). Only a piece of the grammar (`fi`, `esac`, a `for`
            // header) is passed over: the engine's reading of the whole call holds its
            // commands. Any other command the rules cannot read alone holds the call.
            if audit.action_id == "shell.invalid" {
                return !shell::grammar_piece(command, backquoted);
            }
            let parts = audit
                .shape
                .iter()
                .flat_map(|s| s.parts.iter())
                .collect::<Vec<_>>();
            // A call the rules class whole, with no parts (`ssh host ls`: `effect:env.shell`),
            // or one an entry besides its unread parts raised above the dial (an environment
            // floor: `grep kubectl README`). (The engine gives `unknown` and `shell.opaque` a
            // part, so neither is ever here alone.)
            let unread_level = parts
                .iter()
                .filter(|p| unread(p))
                .map(|p| p.level)
                .max()
                .unwrap_or(0);
            parts.iter().any(|p| !unread(p) && p.level > ask.rules.dial)
                || (audit.level > ask.rules.dial && audit.level > unread_level)
        })
}
