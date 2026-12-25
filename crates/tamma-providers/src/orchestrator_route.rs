//! The Orchestrator's routing of an agent's ask.
//!
//! An agent never asks the person directly. Every tool approval the rules do not run outright
//! comes here, and [`route`] decides, bound by rules, who answers. Below, "the person answers"
//! holds for a turn that is not a workflow step's (the main chat's own agent). From a workflow
//! step no ask reaches the person (owner's rule, v0.1.61): whatever would go to the person the
//! Orchestrator refuses instead, with what the agent may do (stay within the step's scope, or
//! report the blocker back to the Orchestrator, which decides whether to ask in the main chat:
//! `OrchestratorAnswer::StepHeld`, applied by the live turn after this routing).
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
//! - An ask the rules hold only because a `cd` in it goes back to the shell session's previous
//!   folder, which the turn does not know (`cd "$OLDPWD"`, `cd -`; gridcalc v0.1.54 ask 38),
//!   and which they would run were that folder the one the call starts in: whatever the rules
//!   alone would do with it (above the dial, always-ask, a guard), it goes to the
//!   Orchestrator's model ([`RouteRule::Unclear`], [`RouteTo::Judge`]), never straight to the
//!   person [`tamma_decide::orchestrator::route::unknown_folder_only`]. The model sees the whole call and is told the folder is
//!   unknown; the engine allows its list only inside a verified sandbox. Where the turn knows
//!   the folder (the session's previous command left it with a sure `cd`), the rules place the
//!   `cd` themselves and no model is asked.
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
//!   read-only step's guard the rules could not answer:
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
//!
//! The rules above live in [`tamma_decide::orchestrator::route`], shared with
//! `tamma-shell-reader`; this module brings the desktop's approval policy to them ([`Port`]).
pub use tamma_decide::orchestrator::ASK_PERSON_ACTION;

use crate::approvals::ReadPolicy;
use crate::driver::ApprovalRequest;
use std::path::Path;
use tamma_decide::decision::{AskedBy, AuditEvent, OrchestratorAnswer, ReasonCode, Routing};
use tamma_decide::orchestrator::AskPolicy;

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
    /// The rules' reading of the call with the session's previous folder taken as the start
    /// folder, made once for the ask however often the router and the judge look
    /// ([`Port::runs_back_in_start`]).
    back: std::sync::OnceLock<BackInStart>,
}

/// The rules' reading of an ask's call were the shell session's previous folder the folder it
/// starts in ([`AskPolicy::runs_back_in_start`]).
#[derive(Debug, Default)]
struct BackInStart {
    runs: bool,
    parts: Vec<(String, u8)>,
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
            back: std::sync::OnceLock::new(),
        }
    }

    /// Runs `f` on this ask as the shared router and judge see it: the desktop's policy behind
    /// a [`Port`].
    pub(crate) fn with_shared<R>(
        &self,
        f: impl FnOnce(&tamma_decide::orchestrator::Ask<'_>) -> R,
    ) -> R {
        let port = Port {
            policy: self.policy,
            root: self.root,
            req: self.req,
            editing: std::cell::OnceCell::new(),
            back: &self.back,
        };
        f(&tamma_decide::orchestrator::Ask {
            policy: &port,
            root: self.root,
            tool_name: &self.req.tool_name,
            input: &self.req.input,
            shell: is_shell(self.req),
            rules: self.rules,
            level: self.level,
            guard: self.guard,
            asked_by: self.asked_by.clone(),
        })
    }
}

/// Whether `ask` runs containers in a way Tamma cannot fully read: no model is asked about it.
pub(crate) fn unread_container(ask: &Ask<'_>) -> bool {
    ask.with_shared(tamma_decide::orchestrator::route::unread_container)
}

/// The desktop's approval policy for one ask, as [`tamma_decide::orchestrator`] asks it.
#[derive(Debug)]
pub(crate) struct Port<'a> {
    policy: &'a ReadPolicy,
    root: Option<&'a Path>,
    req: &'a ApprovalRequest,
    /// The same policy in a step that may edit, made once when first needed.
    editing: std::cell::OnceCell<ReadPolicy>,
    /// The ask's own [`Ask::back`].
    back: &'a std::sync::OnceLock<BackInStart>,
}

impl Port<'_> {
    /// The rules' reading of the call with the session's previous folder taken as the start
    /// folder: made once per ask.
    fn back_in_start(&self) -> &BackInStart {
        self.back.get_or_init(|| self.read_back_in_start())
    }

    fn read_back_in_start(&self) -> BackInStart {
        // Only while the session's previous folder is unknown, for a shell call that names it.
        if self.policy.shell_oldpwd.is_some() || !is_shell(self.req) {
            return BackInStart::default();
        }
        let Some(command) = self.req.input.get("command").and_then(|c| c.as_str()) else {
            return BackInStart::default();
        };
        let Some(start) = self.root else {
            return BackInStart::default();
        };
        if !tamma_decide::orchestrator::shell::names_previous_folder(command) {
            return BackInStart::default();
        }
        let back = ReadPolicy {
            shell_oldpwd: Some(start.to_path_buf()),
            ..self.policy.clone()
        };
        let (_, audit) = back.decide_with_audit("", "", self.root, self.req);
        let parts = audit
            .shape
            .iter()
            .flat_map(|s| s.parts.iter())
            .map(|p| (p.action_id.clone(), p.level))
            .collect::<Vec<_>>();
        let within =
            audit.level <= audit.dial && audit.level < tamma_decide::decision::ALWAYS_HUMAN;
        let allowed = within
            && ((!audit.escalate
                && audit.outcome == tamma_decide::decision::DecisionOutcome::Proceed)
                // A read-only step's guard the Orchestrator answers itself with an allow.
                || (!self.policy.worktree_edits
                    && audit.reason.code() == ReasonCode::OutOfScope
                    && back
                        .read_only_step_answer(self.root, self.req)
                        .is_some_and(OrchestratorAnswer::allows)));
        // Where the `cd` really lands is not known, so the line may write only into the run's
        // temporary folder (no project write or delete, which a folder of the agents' own
        // settings or the CI's would take), and every path it names must stay what it is
        // wherever that is ([`tamma_decide::matrix::unknown_folder_words_ok`]).
        let runs = allowed
            && !back.writes_outside_scratch(self.root, self.req)
            && tamma_decide::matrix::unknown_folder_words_ok(
                command,
                start,
                self.policy.scratch_dir.as_deref(),
                &self.policy.shell_env(),
            );
        BackInStart { runs, parts }
    }
}

#[cfg(test)]
std::thread_local! {
    /// How many calls the rules classed through a [`Port`] on this thread: what a test counts to
    /// show the judge classes each path once.
    pub(crate) static CLASSED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl AskPolicy for Port<'_> {
    fn worktree_edits(&self) -> bool {
        self.policy.worktree_edits
    }

    fn inherited_env(&self) -> tamma_decide::matrix::InheritedEnv {
        self.policy.shell_env()
    }

    fn spend_over_limit(&self) -> bool {
        self.policy.spend_over_limit
    }

    fn decide(&self, tool: &str, input: &serde_json::Value, editing: bool) -> AuditEvent {
        #[cfg(test)]
        CLASSED.with(|n| n.set(n.get() + 1));
        let call = ApprovalRequest {
            request_id: "judge-target".into(),
            tool_name: tool.into(),
            input: input.clone(),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(crate::tool_actions::ToolSet::Claude),
        };
        let policy = if editing {
            self.editing.get_or_init(|| ReadPolicy {
                worktree_edits: true,
                ..self.policy.clone()
            })
        } else {
            self.policy
        };
        policy.decide_with_audit("", "", self.root, &call).1
    }

    fn held_beyond_reading(&self) -> bool {
        self.policy.held_beyond_reading(self.root, self.req)
    }

    fn held_by_hard_guard(&self) -> bool {
        self.policy.held_by_hard_guard(self.root, self.req)
    }

    fn read_only_step_answer(&self) -> Option<OrchestratorAnswer> {
        self.policy.read_only_step_answer(self.root, self.req)
    }

    fn soft_scope_guard(&self) -> bool {
        self.policy.soft_scope_guard(self.root, self.req).is_some()
    }

    fn writes_outside_scratch(&self) -> bool {
        self.policy.writes_outside_scratch(self.root, self.req)
    }

    fn runs_back_in_start(&self) -> bool {
        self.back_in_start().runs
    }

    fn back_in_start_parts(&self) -> Vec<(String, u8)> {
        let back = self.back_in_start();
        if back.runs {
            back.parts.clone()
        } else {
            Vec::new()
        }
    }

    fn in_scratch(&self, path: &str) -> bool {
        let Some(scratch) = self.policy.scratch_dir.as_deref() else {
            return false;
        };
        let path = Path::new(path.trim());
        if !path.is_absolute()
            || path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return false;
        }
        let real = |p: &Path| tamma_core::paths::canonicalize(p).ok();
        // The file may not be there yet: its folder must be.
        let (Some(scratch), Some(parent)) = (real(scratch), path.parent().and_then(real)) else {
            return false;
        };
        parent.starts_with(&scratch)
            && std::fs::symlink_metadata(path).map_or(true, |m| !m.file_type().is_symlink())
    }

    fn sandbox_verified(&self) -> bool {
        self.policy.sandbox_verified
    }
}

/// Who answers `ask`, the rule that bound it, and the Orchestrator's answer when it answers.
/// Synchronous: a clear ask is decided here by the rules, with no model call
/// ([`tamma_decide::orchestrator::route`]).
pub fn route(ask: &Ask<'_>) -> Routing {
    ask.with_shared(tamma_decide::orchestrator::route)
}

/// Whether the call changes the user or the privileges anywhere
/// ([`tamma_decide::orchestrator::shell::elevates`]).
pub(crate) fn elevates(req: &ApprovalRequest) -> bool {
    tamma_decide::orchestrator::shell::elevates(&req.input)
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
