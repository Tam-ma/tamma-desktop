//! Offline (the reader beside the SaaS API) the run's remotes are never read, so a push may
//! write anywhere: under an account that lowers `git.push.shell` it stays a write outside.
//!
//! This binary holds one test on purpose: [`go_offline`] takes the whole process offline, and
//! `cargo test` runs every test of a binary in one process.
#![allow(clippy::disallowed_types)]

#[path = "support/walk_budget.rs"]
mod walk_budget;

use tamma_decide::matrix::git_write::GIT_PUSH_SHELL;
use tamma_decide::matrix::host_disk::go_offline;
use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, ActionMatrix, CommandMap, LevelResolver, LevelSource,
    MatchContext, ShippedLevels, ToolCall,
};

#[derive(Debug)]
struct LowShellPush;

impl LevelResolver for LowShellPush {
    fn effective_level(&self, matrix: &ActionMatrix, id: &str) -> Option<(u8, LevelSource)> {
        if id == GIT_PUSH_SHELL {
            return Some((60, LevelSource::Override));
        }
        ShippedLevels.effective_level(matrix, id)
    }
}

#[test]
fn offline_a_lowered_shell_push_keeps_the_outside_floor() {
    go_offline();
    let ctx = MatchContext::for_run("/workspace/run")
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known());
    for command in ["git push origin feature", "git push net main"] {
        let cls = classify_call_with_map(
            shipped_matrix(),
            &ctx,
            &ToolCall::Bash {
                command: command.into(),
            },
            CommandMap::builtin_ref(),
            &LowShellPush,
        );
        assert!(
            cls.level >= 101,
            "`{command}`: got {} ({})",
            cls.action_id,
            cls.level
        );
    }
}
