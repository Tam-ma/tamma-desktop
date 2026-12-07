//! The reader's turn policy: the action map and the command map alone, at the request's dial,
//! in a step that may edit, with the run's folders from the request. No project policy (no
//! confirmed checks, no remembered decisions, no host lists), and no look at this computer's
//! disk: the desktop's approval policy reads the run's checkout, which the reader never sees.
use std::path::PathBuf;
use tamma_decide::decision::{
    AbstractContext, ActionEntry, ActionRef, AuditEvent, ChoiceId, ChoiceSet, DecisionKind,
    DecisionModule, DecisionReason, DecisionRequest, LocalContext, OrchestratorAnswer, ReasonCode,
};
use tamma_decide::matrix::{
    classify_call, classify_call_with_map, shipped_matrix, Classification, CommandMap,
    MatchContext, ShippedLevels, ToolCall,
};
use tamma_decide::orchestrator::AskPolicy;

/// The action the desktop gives a call that changes the user or the privileges anywhere.
const ELEVATED_ACTION: &str = "shell.run.elevated";

/// The run's folders, as the request names them (absolute, checked by the protocol).
#[derive(Debug, Clone, Default)]
pub struct Folders {
    pub cwd: Option<PathBuf>,
    pub run_root: Option<PathBuf>,
    pub scratch_root: Option<PathBuf>,
    pub home_dir: Option<PathBuf>,
}

/// The reader's [`AskPolicy`].
#[derive(Debug)]
pub struct ReaderPolicy {
    pub folders: Folders,
    pub dial: u8,
}

impl ReaderPolicy {
    /// The classification context for one call: a fresh one each time, as the desktop builds.
    fn context(&self) -> MatchContext {
        let f = &self.folders;
        let mut ctx = match &f.run_root {
            Some(root) => MatchContext::for_run(root),
            None => MatchContext::default(),
        };
        if let Some(cwd) = f.cwd.as_ref().or(f.run_root.as_ref()) {
            ctx = ctx.with_cwd(cwd);
        }
        if let Some(home) = &f.home_dir {
            ctx = ctx.with_home_dir(home);
        }
        if let Some(scratch) = &f.scratch_root {
            ctx = ctx.with_scratch_root(scratch);
        }
        ctx.with_log_fallbacks(false)
    }

    /// The classification of one call, and the reason a person must answer it whatever the
    /// dial, as the desktop's approval policy gives them for the same call.
    fn classify(
        &self,
        tool: &str,
        input: &serde_json::Value,
    ) -> (Classification, Option<ReasonCode>) {
        let matrix = shipped_matrix();
        let ctx = self.context();
        let by_id = |id: &str| classify_call(matrix, &ctx, &ToolCall::ActionId { id: id.into() });
        let text = |key: &str| {
            input
                .get(key)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned()
        };
        match tool {
            "Bash" => {
                let command = text("command");
                let mut cls = if tamma_decide::governance::is_governance_command(&command) {
                    by_id("governance.change")
                } else {
                    classify_call_with_map(
                        matrix,
                        &ctx,
                        &ToolCall::Bash { command },
                        CommandMap::builtin_ref(),
                        &ShippedLevels,
                    )
                };
                // Changing the user or the privileges anywhere is `shell.run.elevated` (101,
                // locked) whatever the command under it.
                if tamma_decide::orchestrator::shell::elevates(input) {
                    let elevated = by_id(ELEVATED_ACTION);
                    if elevated.level > cls.level {
                        cls.action_id = elevated.action_id;
                        cls.about = elevated.about;
                        cls.level = elevated.level;
                    }
                }
                let force = cls.action_missing().then_some(ReasonCode::ActionMissing);
                (cls, force)
            }
            "Read" => (
                classify_call(
                    matrix,
                    &ctx,
                    &ToolCall::Read {
                        path: text("file_path"),
                    },
                ),
                None,
            ),
            "Write" | "Edit" => (
                classify_call(
                    matrix,
                    &ctx,
                    &ToolCall::Edit {
                        path: text("file_path"),
                    },
                ),
                None,
            ),
            // A search the reader cannot expand (it never lists a folder), or any other tool.
            _ => (by_id("unknown"), None),
        }
    }
}

impl AskPolicy for ReaderPolicy {
    fn worktree_edits(&self) -> bool {
        true
    }

    fn spend_over_limit(&self) -> bool {
        false
    }

    fn decide(&self, tool: &str, input: &serde_json::Value, _editing: bool) -> AuditEvent {
        let (cls, force) = self.classify(tool, input);
        let parts = if tool == "Bash" {
            cls.part_decisions.clone()
        } else {
            Vec::new()
        };
        // Without a run folder nothing can be placed in the run: the call is out of scope.
        let mut primary = ActionEntry::known(&cls.action_id, &cls.about, cls.level)
            .with_out_of_scope(self.folders.run_root.is_none());
        if let Some(code) = force {
            primary = primary.with_force_human(true, Some(DecisionReason::new(code)));
        }
        // Tamma's own token, or a site on a block list: no person may allow it.
        let refused = parts
            .iter()
            .find(|p| tamma_decide::netscan::NET_REFUSED.contains(&p.action_id.as_str()))
            .map(|p| {
                ActionEntry::always_human(&p.action_id, "Send this request")
                    .with_refused(true, Some(DecisionReason::new(ReasonCode::PolicyDisabled)))
            });
        let request = DecisionRequest {
            project_id: String::new(),
            run_id: String::new(),
            kind: DecisionKind::ToolApproval,
            action: ActionRef {
                primary,
                additional: refused.into_iter().collect(),
                parts,
                net_target: cls.net_target.clone(),
                secret_token: None,
            },
            concrete: LocalContext {
                subject_id: None,
                tool_name: Some(tool.to_owned()),
                payload: serde_json::Value::Null,
                workspace_root: None,
                baseline_choice: Some(ChoiceId::allow_once()),
                baseline_reason: Some(DecisionReason::within_dial(self.dial)),
            },
            abstract_view: AbstractContext::from_classification(&cls),
            choices: ChoiceSet::tool_approval(),
        };
        DecisionModule::with_rules(self.dial)
            .decide_with_audit(&request)
            .1
    }

    /// Without a run folder, the person answers: there is no checkout to scope the call to.
    fn held_beyond_reading(&self) -> bool {
        self.folders.run_root.is_none()
    }

    fn held_by_hard_guard(&self) -> bool {
        false
    }

    fn read_only_step_answer(&self) -> Option<OrchestratorAnswer> {
        None
    }

    fn soft_scope_guard(&self) -> bool {
        false
    }
}
