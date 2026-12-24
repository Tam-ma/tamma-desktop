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
//!   That is a tool the harness does not have, a shell command the engine could not take
//!   apart or reduce (`unknown`, `shell.opaque`, level 101) whose programs the command map
//!   lists, or a level above the dial that comes only from parts the rules could not read (a file written then read or
//!   run, or a structural disqualifier such as `$(…)` naming the files a program reads, which
//!   the rules place at `fs.read.outside`), in a step that may edit or in a read-only one (the
//!   read-only step's own guard is classed by the judge from the actions the model names). The
//!   model names the actions the call performs; the engine decides by their levels.
//!   Nothing that is policy is ever unclear: a managed refusal (never an ask), a widening of
//!   the sandbox's permissions (`shell.run.unsandboxed`, level 101: Codex's permission asks;
//!   Claude's `dangerouslyDisableSandbox` is stripped and classed as its command since #601),
//!   a known always-human action (level 101), an always-ask rule, a part whose own action is
//!   above the dial, or a policy or scope guard that holds the call besides its being unread
//!   (extra grants, a changed check, a folder outside the checkout, no checkout:
//!   [`super::AskPolicy::held_beyond_reading`]), which goes to the person as
//!   [`RouteRule::GuardNeedsPerson`]. The access floor is in the audit itself.
//!   [`super::judge`] maps the model's reply; the caller runs the model turn.
//!   A shell call the engine could not read whole is first read command by command, with the
//!   wrappers in front taken off (`env`, `nohup`, `xargs`, `bash -c`, ...): one the engine
//!   reads above the dial itself (`ssh host ls` inside a `case`, behind `env`) is a known
//!   escalation, and goes to the person as always-ask, with no model call.
//! - An ask the rules hold only because a `cd` in it goes back to the shell session's previous
//!   folder, which the turn does not know (`cd "$OLDPWD"`, `cd -`; gridcalc v0.1.54 ask 38),
//!   and which they would run were that folder the one the call starts in: whatever the rules
//!   alone would do with it (above the dial, always-ask, a guard), it goes to the
//!   Orchestrator's model ([`RouteRule::Unclear`], [`RouteTo::Judge`]), never straight to the
//!   person [`unknown_folder_only`]. The model sees the whole call and is told the folder is
//!   unknown; the engine allows its list only inside a verified sandbox. Where the turn knows
//!   the folder (the session's previous command left it with a sure `cd`), the rules place the
//!   `cd` themselves and no model is asked.
//! - A tool on an MCP server the action map does not know (`mcp.unclassified`, the MCP
//!   fallback, level 101) is unread, not policy: it goes to the Orchestrator's model
//!   ([`RouteRule::Unclear`], [`RouteTo::Judge`]), never straight to the person, unless a
//!   policy or scope guard holds it too. The engine decides by the levels of the actions the
//!   model names (`mcp.read.unverified`, `mcp.write.unverified`, ...).
//! - **Always-ask** actions (level 101) go to the person ([`RouteRule::AlwaysAsk`]).
//! - A shell call that runs a program the command map does not list (`ACTION.MISSING`), as a
//!   part or inside a structure the engine could not read, goes to the person as always-ask,
//!   with no model call: only the map says what a program does, and the model's word that an
//!   unlisted program stays on this computer is never enough (supervisor's rule for #1100).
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
//!   read-only step's guard the rules could not answer:
//!   [`super::AskPolicy::soft_scope_guard`]): the Orchestrator's model triages it
//!   ([`RouteRule::GuardTriage`], [`RouteTo::Judge`]; owner's rule: agents ask the
//!   Orchestrator, and only the Orchestrator decides a person is needed). It may refuse it with
//!   guidance for the agent, or pass it to the person; it is never offered an allow
//!   (the desktop's `orchestrator_judge::triage`).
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
use super::shell::{segments, Segment};
use super::Ask;
use crate::decision::{
    OrchestratorAnswer, ReasonCode, RouteKind, RouteRule, RouteTo, Routing, ALWAYS_HUMAN,
};
use crate::matrix::{MapRejectionReason, PartDecision, ACTION_MISSING};

/// The agent asking the person a question ([`RouteRule::AgentQuestion`]).
pub const ASK_PERSON_ACTION: &str = "agent.ask.person";

/// The MCP fallback: a tool on a server the action map does not know.
pub const MCP_UNCLASSIFIED: &str = "mcp.unclassified";

/// Who answers `ask`, the rule that bound it, and the Orchestrator's answer when it answers.
/// Synchronous: a clear ask is decided here by the rules, with no model call.
pub fn route(ask: &Ask<'_>) -> Routing {
    let mut routing = route_by_rules(ask);
    // Held only because a `cd` in it goes back to the shell session's previous folder, which
    // the turn does not know (`cd "$OLDPWD"`, `cd -`): the rules run it as it is were that the
    // folder the call starts in. That is not policy, and the person is never asked straight
    // from it: the Orchestrator's model sees the whole call and the run's folder and names
    // what it does, and the engine decides from that ([`super::judge`]). Only what the rules
    // would otherwise put to the person (above the dial, always-ask, a guard) goes there; an
    // agent's question or a change of user never does.
    let to_person = routing.to == RouteTo::Person
        && matches!(
            routing.rule,
            RouteRule::AboveDial | RouteRule::AlwaysAsk | RouteRule::GuardNeedsPerson
        );
    if to_person
        && ask.rules.action_id != ASK_PERSON_ACTION
        && !(ask.shell && super::shell::elevates(ask.input))
        && unknown_folder_only(ask)
    {
        routing.to = RouteTo::Judge;
        routing.rule = RouteRule::Unclear;
        routing.kind = Some(RouteKind::Unclear);
        routing.answer = None;
    }
    // A form matched but a `when` fact of its action did not hold: the rules could not settle
    // what the call does. The person answers, as for a script the rules cannot read; the model
    // never maps it. Not when the folder a `cd` goes back to is unknown: every word's facts
    // then fail for that alone, and the model sees the whole call told the folder is unknown,
    // while the engine reads each word itself (recorded ask 38).
    if routing.to == RouteTo::Judge && !unknown_folder_only(ask) && when_fact_failed(ask) {
        routing.to = RouteTo::Person;
        routing.rule = RouteRule::AlwaysAsk;
        routing.kind = Some(RouteKind::AlwaysAsk);
        routing.answer = None;
    }
    routing
}

/// Whether a part of a shell call matched a form whose action's `when` facts did not hold
/// ([`crate::matrix::command_map::WHEN_FACT_FAILED`]), and those facts are ones the model's
/// list cannot settle ([`unsettled_beyond_targets`]).
fn when_fact_failed(ask: &Ask<'_>) -> bool {
    ask.shell
        && ask
            .rules
            .shape
            .iter()
            .flat_map(|s| s.parts.iter())
            .any(|p| {
                p.reason == crate::matrix::command_map::WHEN_FACT_FAILED
                    && unsettled_beyond_targets(p)
            })
}

/// The `when` facts the engine reads from the paths and hosts a model's list names (where a
/// path is, whether git tracks it, what a host is, whether a request sends a body): a failed
/// one is settled by the targets the list names, as for any other part the rules could not
/// read (`cat` on a path behind `nohup`).
const TARGET_FACTS: &[&str] = &["path.scope", "path.tracked", "url.host", "request.body"];

/// Whether `part`'s program has a form, for its subcommand, whose action's `when` names a fact
/// no list of paths and hosts settles: a container's mounts, a database's place, what SQL does
/// (`docker compose up`, `sqlite3`). Read from the command map and the matrix.
fn unsettled_beyond_targets(part: &PartDecision) -> bool {
    let matrix = crate::matrix::shipped_matrix();
    let Some(forms) = crate::matrix::CommandMap::builtin_ref().forms_for(&part.command) else {
        return false;
    };
    forms
        .iter()
        .filter(|f| {
            part.subcommand.as_deref().is_none_or(|sub| {
                f.subcommand.first().map(String::as_str) == Some(sub)
                    || f.subcommand.join(" ") == sub
            })
        })
        .filter_map(|f| matrix.action_by_id(&f.action_id))
        .any(|a| a.when.keys().any(|k| !TARGET_FACTS.contains(&k.as_str())))
}

/// [`route`], by the rules alone.
fn route_by_rules(ask: &Ask<'_>) -> Routing {
    let guard = ask.guard;
    let routing = |to, rule, answer| Routing {
        to,
        rule,
        guard,
        answer,
        asked_by: ask.asked_by.clone(),
        judge: None,
        in_main_chat: false,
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
    if ask.shell && super::shell::elevates(ask.input) {
        return routing(RouteTo::Person, RouteRule::GuardNeedsPerson, None);
    }
    // Unclear to the rules: the model maps it, unless the engine reads a command in it above
    // the dial itself.
    let unclear = || {
        if known_escalation(ask)
            || runs_unlisted_program(ask)
            || runs_unread_program_path(ask)
            || runs_fetched_package(ask)
        {
            routing(RouteTo::Person, RouteRule::AlwaysAsk, None)
        } else if ask.policy.held_beyond_reading() || read_only_write(ask) {
            // A policy or scope guard holds it too, or a read-only step's line writes the
            // checkout by a part the rules read: the model's list could only say what the
            // unread parts do, so the person answers.
            routing(RouteTo::Person, RouteRule::GuardNeedsPerson, None)
        } else {
            routing(RouteTo::Judge, RouteRule::Unclear, None)
        }
    };
    // A tool the harness does not have, or a command the engine could not take apart whose
    // other parts are all within the dial: the rules cannot read it either way. (A program the
    // command map does not know is always-ask below: the person answers it, never the model.)
    if guard == ReasonCode::UnknownAction
        || (unreadable_shell(&ask.rules.action_id) && ask.shell && read_parts_within_dial(ask))
    {
        return unclear();
    }
    // A tool on an MCP server the action map does not know (`mcp.unclassified`, level 101 as
    // the MCP fallback): unread, not policy. The Orchestrator's model names the actions it
    // performs and the engine decides by their levels; the person is never asked straight
    // from it. Its allow of a read is remembered for the tool (Layer 3).
    if ask.rules.action_id == MCP_UNCLASSIFIED {
        return unclear();
    }
    let always_ask = ask.level >= ALWAYS_HUMAN
        || matches!(guard, ReasonCode::AlwaysHuman | ReasonCode::ActionMissing);
    if always_ask {
        return routing(RouteTo::Person, RouteRule::AlwaysAsk, None);
    }
    if ask.level > ask.rules.dial {
        // Above the dial only because of parts the rules could not read: the model maps it.
        // A read-only step's guard is not a reason of its own (the judge classes the step's
        // scope by the actions it names), but any other scope guard is, and the person
        // answers.
        if (guard == ReasonCode::ExceedsDial || read_only_step_guard(ask))
            && only_unread_parts_reach(ask)
        {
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
        if let Some(answer) = ask.policy.read_only_step_answer() {
            return routing(RouteTo::Orchestrator, RouteRule::ReadOnlyStep, Some(answer));
        }
        // Only a soft scope guard holds it: the Orchestrator's model refuses it with guidance
        // or passes it to the person. It can never allow it.
        if ask.policy.soft_scope_guard() {
            return routing(RouteTo::Judge, RouteRule::GuardTriage, None);
        }
    }
    routing(RouteTo::Person, RouteRule::GuardNeedsPerson, None)
}

/// Whether `ask` asks only because a `cd` in it goes back to the shell session's previous
/// folder (`cd "$OLDPWD"`, `cd -`, `cd ~-`), which the turn does not know (gridcalc v0.1.54 ask
/// 38): were that folder the one the call starts in, the rules would run the call as it is, at
/// the turn's dial and step, or the Orchestrator's read-only answer allows it
/// ([`super::AskPolicy::runs_back_in_start`]). Every other
/// reason an ask holds (a secret, `sudo`, a write out of the run, a part above the dial) holds it
/// there too, and is decided by the rules as before.
pub fn unknown_folder_only(ask: &Ask<'_>) -> bool {
    ask.shell && ask.policy.runs_back_in_start()
}

/// Whether the guard that holds `ask` is the read-only step's alone: out of scope, and no
/// other policy or scope guard holds it besides its being unread
/// ([`super::AskPolicy::held_beyond_reading`] leaves out only the read-only step).
///
/// A line the rules read as a change to project files (a redirect into the checkout, an edit
/// beside the unread part) is not: the judge maps only the unread parts, so the write the
/// rules did read would never be classed. It is refused or asked as before.
fn read_only_step_guard(ask: &Ask<'_>) -> bool {
    ask.guard == ReasonCode::OutOfScope
        && !ask.policy.worktree_edits()
        && ask.shell
        && !ask.policy.held_beyond_reading()
        && !read_only_write(ask)
}

/// Whether a read-only step's ask writes outside the run's temporary folder by a part the
/// rules read themselves (a redirect into the checkout beside an unread part): the judge maps
/// only the unread parts, so that write would never be classed. Another tool has no parts the
/// rules read: the judge classes all it does in the step's scope.
fn read_only_write(ask: &Ask<'_>) -> bool {
    !ask.policy.worktree_edits() && ask.shell && ask.policy.writes_outside_scratch()
}

/// The program that lists every process on the machine.
const HOST_PROCESS_LIST: &str = "ps";

/// Whether a shell ask is above the dial only for `ps`: every part above the dial is `ps`
/// reading outside the run (`fs.read.outside`), at least one is, they carry the ask's level,
/// and no extra grant or changed check holds the call too.
fn only_host_process_list(ask: &Ask<'_>) -> bool {
    if !ask.shell || ask.policy.held_by_hard_guard() {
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
pub fn unread(part: &PartDecision) -> bool {
    unproven(part) || part.reason == ACTION_MISSING || unreadable_shell(&part.action_id)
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

/// Whether a shell call runs a program the command map does not list (`ACTION.MISSING`), as a
/// part the rules read or as a command inside a structure they could not (`eval`, a `case`,
/// behind a wrapper). Only the command map says what a program does; the model's reading of an
/// unlisted one (a deploy named a local run, or a read) is never enough to run it, so the
/// person answers, and the model is not asked (supervisor's rule for #1100: an unlisted
/// program just asks). Their answer is remembered for the command as written
/// ([`crate::approval_memory`]).
fn runs_unlisted_program(ask: &Ask<'_>) -> bool {
    if !ask.shell {
        return false;
    }
    fn unlisted<'a>(mut parts: impl Iterator<Item = &'a PartDecision>) -> bool {
        parts.any(|p| p.reason == ACTION_MISSING)
    }
    if unlisted(ask.rules.shape.iter().flat_map(|s| s.parts.iter())) {
        return true;
    }
    // The commands as the engine's parser reads them, so a quoted `(a|b)` or `{print $2}`
    // is never taken for a command of its own; the text split only where it cannot read them.
    super::shell::parsed_segments(ask.input, ask.root)
        .unwrap_or_else(|| segments(ask.input))
        .into_iter()
        .flat_map(|seg| match seg {
            // Each command, and whether it is the one the segment's wrappers run in the end.
            Segment::Runs(commands) => {
                let last = commands.len().saturating_sub(1);
                commands
                    .into_iter()
                    .enumerate()
                    .map(|(i, c)| (c, i == last))
                    .collect::<Vec<_>>()
            }
            Segment::Hidden => Vec::new(),
        })
        .collect::<std::collections::BTreeSet<_>>()
        .iter()
        .any(|(command, innermost)| {
            // The command, and the program word alone of the one the wrappers run: a command
            // the engine cannot read on its own (`frobnicate a >&2 <&0`) still names its
            // program. A wrapper's own word (`nohup`, `env`) names no program; the command it
            // runs is checked as itself.
            let program = command
                .split_whitespace()
                .next()
                .filter(|_| *innermost)
                .unwrap_or(command.as_str());
            [command.as_str(), program].iter().any(|c| {
                let audit = ask
                    .policy
                    .decide("Bash", &serde_json::json!({ "command": c }), false);
                unlisted(audit.shape.iter().flat_map(|s| s.parts.iter()))
            })
        })
}

/// Whether a shell call runs a package a launcher may download first (`npx vite` with no
/// `--no`, `npx -y`, `bunx`, `bun x`, `pnpm dlx`, `yarn dlx`, `pkg@1.0`): what runs is not the
/// project's own program, even when the map lists its name, so the model's reading of that
/// name is never enough. The person answers, and the model is not asked. Read from the command
/// map's launcher table ([`crate::matrix::CommandMap::launched`]).
fn runs_fetched_package(ask: &Ask<'_>) -> bool {
    ask.shell
        && super::shell::parsed_segments(ask.input, ask.root)
            .unwrap_or_else(|| segments(ask.input))
            .into_iter()
            .flat_map(|seg| match seg {
                Segment::Runs(commands) => commands,
                Segment::Hidden => Vec::new(),
            })
            .any(|command| {
                let words = command.split_whitespace().collect::<Vec<_>>();
                matches!(
                    crate::matrix::CommandMap::builtin_ref().launched(&words, 0),
                    crate::matrix::command_map::Launched::Runs { fetches: true, .. }
                )
            })
}

/// Whether a shell call runs a program by a path the rules cannot read: a script whose body
/// the part-by-part pass did not read whole (`./x.sh`, `bash scripts/x.sh`), or any other
/// program file (`bin/tool`, `/tmp/ls`). The rules decide a script they read; one they cannot
/// read is the person's, and the model is not asked (owner's rule for #1100).
fn runs_unread_program_path(ask: &Ask<'_>) -> bool {
    ask.shell
        && ask
            .rules
            .shape
            .iter()
            .flat_map(|s| s.parts.iter())
            .any(|p| p.command == crate::matrix::command_map::UNTRUSTED_PATH)
}

/// Whether a shell call the engine could not read whole has a command in it, between its
/// separators and with its wrappers off, that the engine reads above the dial itself (`ssh
/// host ls` inside a `case` or behind `env`). The person answers, and the model is not asked.
fn known_escalation(ask: &Ask<'_>) -> bool {
    if !ask.shell {
        return false;
    }
    // The commands as the engine's parser reads them, as [`runs_unlisted_program`] does: a
    // quoted `(a|b)` is no command of its own, and the call's folder (`cwd`, `workdir`) is
    // not a command at all. The text is split only where the parser cannot read it.
    let commands = super::shell::parsed_segments(ask.input, ask.root)
        .unwrap_or_else(|| segments(ask.input))
        .into_iter()
        .flat_map(|seg| match seg {
            Segment::Runs(commands) => commands,
            Segment::Hidden => Vec::new(),
        });
    let backquoted = super::shell::backquoted(ask.input);
    commands
        .collect::<std::collections::BTreeSet<_>>()
        .iter()
        .any(|command| {
            let input = serde_json::json!({ "command": command });
            let audit = ask.policy.decide("Bash", &input, false);
            // The split drops quotes, so a command the shell accepts whole may not parse on its
            // own (`ssh host 'echo >'`). Only a piece of the grammar (`fi`, `esac`, a `for`
            // header) is passed over: the engine's reading of the whole call holds its
            // commands. Any other command the rules cannot read alone holds the call.
            if audit.action_id == "shell.invalid" {
                return !super::shell::grammar_piece(command, backquoted);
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
