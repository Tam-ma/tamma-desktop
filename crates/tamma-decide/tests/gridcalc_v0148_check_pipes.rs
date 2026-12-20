//! v0.1.48 benchmark run gridcalc-sort (wf-01a24d4b-4aee-7698-bc29-b2ab46fdf29b), defect 3:
//! two check commands built from the confirmed checks (`npm test`, `npm run lint`) were
//! `shell.opaque` 101 and asked (events 8269-8271 at 22:03:21, 8376-8378 at 22:04:56).
//!
//! The store keeps only the shown (redacted) command, so the raw text is not recorded. The
//! recorded shape pins it down:
//! - The same pipes ran at `test.run` 30 in the same run (event 5517 `npm test 2>&1 | tail -12 ;
//!   npm run lint 2>&1 | tail -4 ; echo <arg> ; sed …`, 7602, 8706). The pipes are not the cause.
//! - In both asked commands the `<grammar_rejected>` part stands exactly where the first
//!   `echo <arg>` is, and that echo has no part of its own. So that echo's one word is what the
//!   reader refused.
//! - Of the words a model writes there, only a whole-array expansion (`${PIPESTATUS[*]}`,
//!   `${PIPESTATUS[@]}`, zsh `${pipestatus[1]}`) or an unquoted `[word]` gives exactly the
//!   recorded parts on v0.1.48 (`${PIPESTATUS[0]}`, `$?`, `$(…)`, `===` do not: they read, or add
//!   parts of their own). `diff - "$TMPDIR/red.sha"` gives 8376's `diff - <arg>` read as fs.read.
//!
//! Each test checks its candidate renders to the exact recorded command line, then that the
//! command runs without asking, as the confirmed checks and an `echo` should.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, Classification, CommandMap, MatchContext,
    ShippedLevels, ToolCall,
};

/// Recorded shown commands (events 8269 and 8376).
const SHOWN_8269: &str =
    "npm test 2>& 1 | grep -E <arg> ; npm run lint 2>& 1 | tail -3 ; echo <arg>";
const SHOWN_8376: &str = "npm test 2>& 1 | tail -12 ; npm run lint 2>& 1 | tail -4 ; echo <arg> ; \
shasum -a <arg> <arg> <arg> <arg> <arg> <arg> | diff - <arg> && echo <arg>";

struct Run {
    tmp: tempfile::TempDir,
    worktree: PathBuf,
}

impl Run {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let worktree = tmp.path().join("worktrees/wf-1");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(tmp.path().join("scratch")).unwrap();
        Self { tmp, worktree }
    }

    /// The run's context: run root = worktree, cwd = run root, `$TMPDIR` = the run's scratch,
    /// and the two checks confirmed on the start card (event 3763: `test: confirmed`,
    /// `lint: lint_confirmed`).
    fn ctx(&self) -> MatchContext {
        MatchContext::for_run(&self.worktree)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_cwd(&self.worktree)
            .with_home_dir(Path::new("/home/dev"))
            .with_scratch_root(self.tmp.path().join("scratch"))
            .with_test_commands(vec![
                vec!["npm".into(), "test".into()],
                vec!["npm".into(), "run".into(), "lint".into()],
            ])
    }

    fn bash(&self, cmd: &str) -> Classification {
        classify_call_with_map(
            shipped_matrix(),
            &self.ctx(),
            &ToolCall::Bash {
                command: cmd.to_owned(),
            },
            CommandMap::builtin_ref(),
            &ShippedLevels,
        )
    }
}

fn cmd_8269(echo_word: &str) -> String {
    format!(
        "npm test 2>&1 | grep -E \"passing|failing\" ; npm run lint 2>&1 | tail -3 ; echo {echo_word}"
    )
}

fn cmd_8376(echo_word: &str) -> String {
    format!(
        "npm test 2>&1 | tail -12 ; npm run lint 2>&1 | tail -4 ; echo {echo_word} ; \
shasum -a 256 test/cli.test.js test/engine.test.js test/ops.test.js test/page.test.js test/sort.test.js \
| diff - \"$TMPDIR/red.sha\" && echo \"red tests unchanged\""
    )
}

fn parts(c: &Classification) -> String {
    c.part_decisions
        .iter()
        .map(|p| format!("{}={}", p.command, p.action_id))
        .collect::<Vec<_>>()
        .join(",")
}

/// The checks' own pipes and an echo of their exit codes run without asking, as the same
/// pipes did in this run at 5517/7602/8706.
fn assert_runs_unasked(cmd: &str, shown: &str) {
    assert_eq!(
        tamma_core::act_events::shown_command(cmd, None),
        shown,
        "candidate must render to the recorded command line"
    );
    let run = Run::new();
    let c = run.bash(cmd);
    assert!(
        c.action_id == "test.run" && c.level <= 30,
        "{cmd}\n  read as {} {} [{}]",
        c.action_id,
        c.level,
        parts(&c)
    );
}

// The words that give the recorded parts on v0.1.48.
const PIPESTATUS_STAR: &str = "\"exit codes: ${PIPESTATUS[*]}\"";
const PIPESTATUS_AT: &str = "\"${PIPESTATUS[@]}\"";
const ZSH_PIPESTATUS: &str = "\"exit ${pipestatus[1]}\"";
const BRACKET_WORD: &str = "[lint]";

#[test]
fn e8269_echo_pipestatus_star_runs_unasked() {
    assert_runs_unasked(&cmd_8269(PIPESTATUS_STAR), SHOWN_8269);
}

#[test]
fn e8269_echo_pipestatus_at_runs_unasked() {
    assert_runs_unasked(&cmd_8269(PIPESTATUS_AT), SHOWN_8269);
}

#[test]
fn e8269_echo_zsh_pipestatus_runs_unasked() {
    assert_runs_unasked(&cmd_8269(ZSH_PIPESTATUS), SHOWN_8269);
}

#[test]
fn e8269_echo_bracket_word_runs_unasked() {
    assert_runs_unasked(&cmd_8269(BRACKET_WORD), SHOWN_8269);
}

#[test]
fn e8376_echo_pipestatus_star_runs_unasked() {
    assert_runs_unasked(&cmd_8376(PIPESTATUS_STAR), SHOWN_8376);
}

#[test]
fn e8376_echo_pipestatus_at_runs_unasked() {
    assert_runs_unasked(&cmd_8376(PIPESTATUS_AT), SHOWN_8376);
}

/// Controls: one element (`${PIPESTATUS[0]}`) and `$?` already read on v0.1.48.
#[test]
fn e8269_control_pipestatus_element_runs_unasked() {
    assert_runs_unasked(&cmd_8269("\"exit: ${PIPESTATUS[0]}\""), SHOWN_8269);
}

#[test]
fn e8376_control_exit_code_runs_unasked() {
    assert_runs_unasked(&cmd_8376("\"EXIT=$?\""), SHOWN_8376);
}
