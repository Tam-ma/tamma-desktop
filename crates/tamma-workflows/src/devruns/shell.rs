//! A broken shell is not a failing step. When the agent's shell commands keep failing the same
//! way (every command, whatever it runs, ends with the same error), the agent cannot run
//! commands: retrying the step, debugging it or repairing it cannot help, and the result of
//! such a turn says nothing about the change. The driver stops the run and tells the person
//! what it saw instead of feeding the turn to the flow (see `driver::devrun_run_stage`).
//!
//! The streak runs across turns and stages of one run: an agent that learns its shell is
//! broken runs one command per turn, so a per-turn count would never see it.

use serde::{Deserialize, Serialize};

/// How many shell failures in a row, with the same error, mean the agent cannot run commands.
/// Each turn's step is retried at most twice before the run asks the person (the debug and
/// coding policies' [`super::debug::MAX_SAME_RESULTS`]); a broken shell usually shows in one or
/// two commands per turn, so five failures cover the first attempt and its retries.
pub const MAX_SAME_SHELL_FAILURES: usize = 5;
/// The longest command and error kept per failure (characters).
const MAX_COMMAND_CHARS: usize = 200;
const MAX_ERROR_CHARS: usize = 500;

/// The reason code of the wait a run stops at when its agent cannot run commands.
pub const CANNOT_RUN_COMMANDS: &str = "cannot_run_commands";

/// One shell command that failed: what ran and what it said (kept on this computer only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellFailure {
    pub command: String,
    pub error: String,
}

/// The shell commands of one turn: how many ran, and the failures at its end (consecutive,
/// oldest first; empty when its last shell command succeeded).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellTally {
    #[serde(default)]
    pub calls: u32,
    #[serde(default)]
    pub trailing_failures: Vec<ShellFailure>,
}

impl ShellTally {
    /// Reads the `shell` part of a provider turn's result (absent: no shell command ran).
    pub fn from_value(v: &serde_json::Value) -> Self {
        serde_json::from_value(v.clone()).unwrap_or_default()
    }
}

fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// The error with what changes from run to run removed: surrounding space, repeated
/// whitespace, and numbers (exit codes stay comparable as `#`, timestamps and pids vanish).
pub fn normalized_error(error: &str) -> String {
    let mut out = String::new();
    let mut in_digits = false;
    for word in error.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        for c in word.chars() {
            if c.is_ascii_digit() {
                if !in_digits {
                    out.push('#');
                }
                in_digits = true;
            } else {
                in_digits = false;
                out.push(c);
            }
        }
        in_digits = false;
    }
    out
}

/// The run's failure streak after `turn`: a turn whose every shell command failed extends it;
/// a turn with a successful command starts it again from its own trailing failures; a turn
/// that ran none leaves it as it was. Bounded to the last [`MAX_SAME_SHELL_FAILURES`].
pub fn extend_streak(previous: &[ShellFailure], turn: &ShellTally) -> Vec<ShellFailure> {
    if turn.calls == 0 {
        return previous.to_vec();
    }
    let all_failed =
        usize::try_from(turn.calls).unwrap_or(usize::MAX) <= turn.trailing_failures.len();
    let mut streak: Vec<ShellFailure> = if all_failed {
        previous.to_vec()
    } else {
        Vec::new()
    };
    streak.extend(turn.trailing_failures.iter().map(|f| ShellFailure {
        command: clip(f.command.trim(), MAX_COMMAND_CHARS),
        error: clip(f.error.trim(), MAX_ERROR_CHARS),
    }));
    let skip = streak.len().saturating_sub(MAX_SAME_SHELL_FAILURES);
    streak.split_off(skip)
}

/// The failure that shows the agent cannot run commands: the last [`MAX_SAME_SHELL_FAILURES`]
/// shell commands all failed with the same error, and they were not all the same command (the
/// same failing test run again is a failing test, not a broken shell).
pub fn broken(streak: &[ShellFailure]) -> Option<&ShellFailure> {
    if streak.len() < MAX_SAME_SHELL_FAILURES {
        return None;
    }
    let last = &streak[streak.len() - MAX_SAME_SHELL_FAILURES..];
    let error = normalized_error(&last[0].error);
    let same_error = last.iter().all(|f| normalized_error(&f.error) == error);
    let commands: std::collections::BTreeSet<&str> =
        last.iter().map(|f| f.command.as_str()).collect();
    (same_error && commands.len() > 1).then(|| &last[last.len() - 1])
}

/// The question on the card the run stops at: what Tamma saw, in the agent's own words.
pub fn question(seen: &ShellFailure) -> String {
    let error = seen.error.trim();
    let error = if error.is_empty() {
        "no output at all".to_owned()
    } else {
        format!("\"{}\"", clip(error, 300))
    };
    format!(
        "The agent cannot run commands: its last {MAX_SAME_SHELL_FAILURES} shell commands all failed the same way ({error}; the last one was `{}`). Tamma stopped instead of retrying, because retrying or debugging cannot fix this. Fix the agent's shell, then try again, or stop.",
        clip(&seen.command, 120)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fail(command: &str, error: &str) -> ShellFailure {
        ShellFailure {
            command: command.into(),
            error: error.into(),
        }
    }

    fn turn(calls: u32, failures: &[(&str, &str)]) -> ShellTally {
        ShellTally {
            calls,
            trailing_failures: failures.iter().map(|(c, e)| fail(c, e)).collect(),
        }
    }

    #[test]
    fn one_command_per_turn_failing_the_same_way_adds_up_across_turns() {
        let mut streak = Vec::new();
        for (i, cmd) in ["echo hi", "npm run lint", "node --test", "ls", "npm test"]
            .iter()
            .enumerate()
        {
            assert!(broken(&streak).is_none(), "after {i}");
            streak = extend_streak(&streak, &turn(1, &[(cmd, "Exit code 1")]));
        }
        assert_eq!(
            broken(&streak).map(|f| f.command.as_str()),
            Some("npm test")
        );
        assert!(question(broken(&streak).unwrap()).contains("\"Exit code 1\""));
    }

    #[test]
    fn a_successful_command_or_a_different_error_breaks_the_streak() {
        let four: Vec<ShellFailure> = (0..4).map(|i| fail(&format!("c{i}"), "boom")).collect();
        // A turn with a success keeps only its own trailing failures.
        let s = extend_streak(&four, &turn(2, &[("c9", "boom")]));
        assert_eq!(s.len(), 1);
        // The same command failing over and over is a failing test, not a broken shell.
        let same: Vec<ShellFailure> = (0..5).map(|_| fail("cargo test", "boom")).collect();
        assert!(broken(&same).is_none());
        // Different errors are different failures.
        let mut mixed = four.clone();
        mixed.push(fail("c5", "other"));
        assert!(broken(&mixed).is_none());
        // Numbers (timestamps, pids) do not make errors differ.
        let stamped: Vec<ShellFailure> = (0..5)
            .map(|i| {
                fail(
                    &format!("c{i}"),
                    &format!("sandbox: pid {i}0{i} died at 12:0{i}"),
                )
            })
            .collect();
        assert!(broken(&stamped).is_some());
        // A turn without shell commands leaves the streak alone.
        assert_eq!(extend_streak(&four, &ShellTally::default()), four);
    }
}
