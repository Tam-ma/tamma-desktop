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
        // It classifies for another computer and reads nothing of this one (`go_offline`): the
        // shell is taken to inherit no variable, as before contexts carried one.
        ctx.with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_log_fallbacks(false)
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
                let mut cls = if tamma_decide::governance::is_governance_command(
                    &command,
                    &ctx.inherited_env,
                ) {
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
                let unread = cls.action_missing()
                    || tamma_decide::orchestrator::shell::hidden_container(
                        input,
                        &cls.part_decisions,
                    );
                let force = unread.then_some(ReasonCode::ActionMissing);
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

    /// The reader classifies a call for another computer: it knows nothing of the environment
    /// that computer's shell inherits, so it gives none, as [`Self::context`] does (the reader
    /// read none before either: it runs offline, `host_disk::go_offline`).
    fn inherited_env(&self) -> tamma_decide::matrix::InheritedEnv {
        self.context().inherited_env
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wrapped_data_heredoc_is_not_governance_change() {
        let wt = PathBuf::from("/home/u/.tamma/worktrees/hash/wf-1");
        let policy = ReaderPolicy {
            folders: Folders {
                cwd: Some(wt.clone()),
                run_root: Some(wt),
                scratch_root: None,
                home_dir: Some(PathBuf::from("/home/u")),
            },
            dial: 75,
        };
        // Both relative imports (`../src/app.js`) and `node:test` + `policy`/`approve` inside a
        // `/bin/zsh -lc` data heredoc body must classify as `fs.write`, never `governance.change`.
        let cmd = concat!(
            "/bin/zsh -lc \"mkdir -p test-support\n",
            "cat > test-support/http.js <<'EOF'\n",
            "import test from 'node:test';\n",
            "import { createApp } from '../src/app.js';\n",
            "const config = { policy: 'strict', approve: true };\n",
            "EOF\"",
        );
        let (cls, _) = policy.classify("Bash", &json!({ "command": cmd }));
        assert_ne!(cls.action_id, "governance.change", "{cls:?}");
        assert_eq!(cls.action_id, "fs.write", "{cls:?}");

        // Real governance commands and interpreter heredocs with governance words stay 101.
        for gov in [
            "/bin/zsh -lc \"cat > notes.txt <<'EOF'\ntamma dial 100\nEOF\"",
            "/bin/zsh -lc \"python3 - <<'PY'\nconfig = 1\nPY\"",
            "python3 - <<'PY'\nconfig = 1\nPY",
        ] {
            let (cls, _) = policy.classify("Bash", &json!({ "command": gov }));
            assert_eq!(cls.action_id, "governance.change", "{gov} -> {cls:?}");
        }
    }
}
