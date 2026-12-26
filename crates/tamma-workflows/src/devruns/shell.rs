//! A broken shell is not a failing step. When the agent's shell commands keep being refused
//! (every command, whatever program it runs, exits with no output of its own, or with a
//! sandbox, spawn or permission error), the agent cannot run commands: retrying the step,
//! debugging it or repairing it cannot help, and the result of such a turn says nothing about
//! the change. A command that ran and failed with real output (a compile error, a failing
//! test) is a failing step, never a broken shell, however often it is run. The driver stops
//! the run and tells the person what it saw instead of feeding the turn to the flow (see
//! `driver::devrun_run_stage`).
//!
//! The streak runs across turns and stages of one run: an agent that learns its shell is
//! broken runs one command per turn, so a per-turn count would never see it.

use serde::{Deserialize, Serialize};

/// How many refused shell commands in a row mean the agent cannot run commands.
/// Each turn's step is retried at most twice before the run asks the person (the debug and
/// coding policies' [`super::debug::MAX_SAME_RESULTS`]); a broken shell usually shows in one or
/// two commands per turn, so five failures cover the first attempt and its retries.
pub const MAX_SAME_SHELL_FAILURES: usize = 5;
/// The longest command and error kept per failure (characters).
const MAX_COMMAND_CHARS: usize = 200;
const MAX_ERROR_CHARS: usize = 500;
/// How many different programs the refused commands must run: a shell that refuses
/// everything refuses whatever runs, while one program's own failure is that program's.
pub const MIN_SHELL_PROGRAMS: usize = 3;
/// The most lines of its own a refusal message has (a test or build log is longer).
const MAX_REFUSAL_LINES: usize = 3;

/// The reason code of the wait a run stops at when its agent cannot run commands.
pub const CANNOT_RUN_COMMANDS: &str = "cannot_run_commands";
/// The reason code of the wait a run stops at when a step's `npm`, `pnpm`, or `yarn` command
/// failed because `~/.npmrc` is closed.
pub const CLOSED_NPMRC: &str = "closed_npmrc";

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
    #[serde(default)]
    pub npmrc_closed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npmrc_failure: Option<ShellFailure>,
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

/// Lines a harness adds around a command's own output when it exits non-zero (`Exit code 1`,
/// `exit status 1`, `Process exited with code 1`, ...): not output of the command.
fn is_wrapper_line(line: &str) -> bool {
    let l = line.trim().trim_end_matches('.').to_ascii_lowercase();
    let l = l.trim_start_matches("error:").trim();
    [
        "exit code",
        "exit status",
        "process exited with code",
        "exited with code",
        "command exited with code",
        "command failed with exit code",
        "return code",
    ]
    .iter()
    .any(|prefix| {
        l.strip_prefix(prefix).is_some_and(|rest| {
            let rest = rest.trim_start_matches([':', ' ']);
            !rest.is_empty()
                && rest
                    .trim_start_matches('-')
                    .chars()
                    .all(|c| c.is_ascii_digit())
        })
    })
}

/// Words that say the command never got to run: the sandbox or the OS refused it, or the
/// shell itself could not start.
fn is_refusal_message(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    let shell_missing = t.contains("no such file or directory")
        && ["/bin/sh", "/bin/bash", "/bin/zsh", "/usr/bin/env"]
            .iter()
            .any(|sh| t.contains(sh));
    shell_missing
        || [
            "operation not permitted",
            "sandbox",
            "seatbelt",
            "command not found",
            "failed to spawn",
            "posix_spawn",
            "could not spawn",
            "cannot spawn",
        ]
        .iter()
        .any(|m| t.contains(m))
}

/// Programs that exit 1 with no output when they find nothing (a search with no match, a
/// test that is false): for them silence is an answer, not a refusal.
const SILENT_ON_NO_MATCH: &[&str] = &[
    "grep", "egrep", "fgrep", "rg", "ag", "ack", "test", "[", "[[", "diff", "cmp", "false",
    "pgrep", "which", "command", "type",
];

/// `git` subcommands that answer with their exit code alone, and the flag that makes them do
/// so (`None`: always). `git status` or `git push` failing with no output is not on the list.
const SILENT_GIT: &[(&str, Option<&str>)] = &[
    ("grep", None),
    ("diff", Some("--quiet")),
    ("diff", Some("--exit-code")),
    ("merge-base", Some("--is-ancestor")),
];

/// Wrappers that run the program named after them.
const WRAPPERS: &[&str] = &["sudo", "env", "time", "exec", "nohup"];

/// A simple command's words as the shell reads them: split at unquoted whitespace, with
/// quotes and backslash escapes removed (`'a b'` is one word `a b`). An unclosed quote runs
/// to the end.
fn shell_words(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                word.extend(chars.by_ref().take_while(|&q| q != '\''));
            }
            '"' => {
                in_word = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' => word.extend(chars.next()),
                        _ => word.push(q),
                    }
                }
            }
            '\\' => {
                in_word = true;
                word.extend(chars.next());
            }
            c if c.is_whitespace() => {
                if in_word {
                    out.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        out.push(word);
    }
    out
}

/// A simple command's words from its program on: past `VAR=value` assignments and wrappers.
fn words(command: &str) -> Vec<String> {
    shell_words(command)
        .into_iter()
        .skip_while(|w| (w.contains('=') && !w.starts_with('=')) || WRAPPERS.contains(&w.as_str()))
        .collect()
}

/// The program a simple command runs, without its directory (empty: none).
fn simple_program(command: &str) -> String {
    words(command)
        .first()
        .map(|w| base_name(w).to_owned())
        .unwrap_or_default()
}

fn base_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// The program a command runs: its first word, past `cd ... &&` steps, `VAR=value`
/// assignments and wrappers (`sudo`, `env`, `time`, `exec`), without its directory.
pub fn program(command: &str) -> String {
    first_command(command).map_or_else(|| simple_program(exit_command(command)), simple_program)
}

/// The first simple command of a command line past its `cd` steps (`cd dir && cmd`: the
/// command run in the folder; none when it only changes folders).
fn first_command(command: &str) -> Option<&str> {
    simple_commands(command)
        .into_iter()
        .find(|c| simple_program(c) != "cd")
}

/// A command line's simple commands, split at `&&`, `||`, `;`, `|`, `|&` and a background
/// `&`, outside quotes. The `&` of a redirection (`2>&1`, `>&2`, `<&0`, `&>file`) is part of
/// its command, not a separator.
fn simple_commands(command: &str) -> Vec<&str> {
    let bytes = command.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match quote {
            Some(q) => {
                if c == b'\\' && q == b'"' {
                    i += 1;
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                b'\\' => i += 1,
                b'\'' | b'"' => quote = Some(c),
                b';' | b'|' | b'&' => {
                    let prev = i.checked_sub(1).map(|p| bytes[p]);
                    let next = bytes.get(i + 1).copied();
                    let redirection = (c == b'&'
                        && (matches!(prev, Some(b'>' | b'<')) || next == Some(b'>')))
                        || (c == b'|' && prev == Some(b'>'));
                    if !redirection {
                        parts.push(&command[start..i]);
                        // `&&`, `||` and `|&` are one separator.
                        if c != b';' && matches!(next, Some(b'&' | b'|')) {
                            i += 1;
                        }
                        start = i + 1;
                    }
                }
                _ => {}
            },
        }
        i += 1;
    }
    parts.push(&command[start.min(command.len())..]);
    parts.into_iter().filter(|p| !p.trim().is_empty()).collect()
}

/// The last simple command of a command line: the one whose exit the shell reports.
fn exit_command(command: &str) -> &str {
    simple_commands(command).last().copied().unwrap_or(command)
}

/// Whether a simple command answers with its exit code alone, so that failing with no output
/// is its answer (no match, not equal, not an ancestor), not a refusal.
fn silent(command: &str) -> bool {
    let w = words(command);
    let Some(first) = w.first() else {
        return false;
    };
    let name = base_name(first);
    if name != "git" {
        return SILENT_ON_NO_MATCH.contains(&name);
    }
    // `git [-C dir] [-c key=value] [--flag] <subcommand> <args> [-- <paths>]`.
    let mut rest = w[1..].iter().map(String::as_str);
    let sub = loop {
        match rest.next() {
            Some("-C" | "-c" | "--git-dir" | "--work-tree") => {
                rest.next();
            }
            // `git -- diff` runs no subcommand; anything else starting with `-` is a flag.
            Some("--") | None => return false,
            Some(o) if o.starts_with('-') => {}
            Some(sub) => break sub,
        }
    };
    // Past `--` come paths, never flags.
    let args: Vec<&str> = rest.take_while(|a| *a != "--").collect();
    SILENT_GIT
        .iter()
        .any(|(s, flag)| *s == sub && flag.is_none_or(|f| args.contains(&f)))
}

/// Whether a failed command looks like the harness refusing to run anything, rather than a
/// command that ran and failed: it printed nothing of its own (only the harness's exit line),
/// or a short message that the sandbox, the OS or the shell refused it.
pub fn refused(failure: &ShellFailure) -> bool {
    let own: Vec<&str> = failure
        .error
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !is_wrapper_line(l))
        .collect();
    if own.is_empty() {
        // The command's first program (past `cd` steps) and the one whose exit it reports.
        let first = first_command(&failure.command);
        return !first.is_some_and(silent) && !silent(exit_command(&failure.command));
    }
    own.len() <= MAX_REFUSAL_LINES && is_refusal_message(&own.join("\n"))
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
/// shell commands were all [`refused`], and they ran at least [`MIN_SHELL_PROGRAMS`]
/// different programs (one program failing over and over is that program's failure).
pub fn broken(streak: &[ShellFailure]) -> Option<&ShellFailure> {
    if streak.len() < MAX_SAME_SHELL_FAILURES {
        return None;
    }
    let last = &streak[streak.len() - MAX_SAME_SHELL_FAILURES..];
    if !last.iter().all(refused) {
        return None;
    }
    let programs: std::collections::BTreeSet<String> =
        last.iter().map(|f| program(&f.command)).collect();
    (programs.len() >= MIN_SHELL_PROGRAMS).then(|| &last[last.len() - 1])
}

/// The `npm`, `pnpm`, or Yarn 1 install failure in `turn` that may have failed because
/// `~/.npmrc` is closed, if any. Only matches when the turn actually closed an existing `~/.npmrc`
/// (`turn.npmrc_closed`). Narrowly matched so ordinary package-manager failures never trigger.
pub fn closed_npmrc(turn: &ShellTally) -> Option<&ShellFailure> {
    if !turn.npmrc_closed {
        return None;
    }
    if let Some(f) = turn.npmrc_failure.as_ref() {
        if tamma_providers::shell_tally::is_closed_npmrc_failure(&f.command, &f.error) {
            return Some(f);
        }
    }
    turn.trailing_failures
        .iter()
        .rev()
        .find(|f| tamma_providers::shell_tally::is_closed_npmrc_failure(&f.command, &f.error))
}

/// Plain message shown on the wait card when a step's package install failed and `~/.npmrc` was
/// closed for the turn. Uses tentative phrasing ("may be because") since a wrong or missing
/// project `.npmrc` token yields the same 401.
pub fn npmrc_question(seen: &ShellFailure) -> String {
    let install = match program(&seen.command).as_str() {
        "pnpm" => "pnpm install",
        "yarn" => "yarn install",
        _ => "npm install",
    };
    format!(
        "This step ran `{}` and could not install packages. This may be because Tamma keeps `~/.npmrc` closed to Codex's commands so they can't read your private registry tokens (or because a token in the project's `.npmrc` is missing or invalid). Install the packages yourself in the project folder (for example with `{install}`), then choose Try again to continue, or Stop.",
        clip(&seen.command, 120)
    )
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
        "The agent cannot run commands: its last {MAX_SAME_SHELL_FAILURES} shell commands, across different programs, were all refused ({error}; the last one was `{}`). Tamma stopped instead of retrying, because retrying or debugging cannot fix this. Fix the agent's shell, then try again, or stop.",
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

    /// The program whose exit the shell reports.
    fn exit_program(command: &str) -> String {
        program(exit_command(command))
    }

    fn turn(calls: u32, failures: &[(&str, &str)]) -> ShellTally {
        ShellTally {
            calls,
            trailing_failures: failures.iter().map(|(c, e)| fail(c, e)).collect(),
            npmrc_closed: false,
            npmrc_failure: None,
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

    const COMPILE_ERROR: &str = "error[E0425]: cannot find value `x` in this scope\n --> src/lib.rs:12:5\n   |\n12 |     x + 1\n   |     ^ not found in this scope\n\nerror: could not compile `foo` (lib) due to 1 previous error\nExit code 101";

    /// One compile error or one stubborn test, seen through many command lines, is a failing
    /// step: it never reads as a broken shell.
    #[test]
    fn a_repeated_build_or_test_failure_is_not_a_broken_shell() {
        let mut streak = Vec::new();
        for cmd in [
            "cargo test",
            "cargo test -p foo",
            "cargo build",
            "cargo test foo -- --nocapture",
            "cd /repo && cargo check",
            "RUST_BACKTRACE=1 cargo test",
        ] {
            streak = extend_streak(&streak, &turn(1, &[(cmd, COMPILE_ERROR)]));
            assert!(broken(&streak).is_none(), "{cmd}");
        }
        // Different programs, same real failure output: still the step's own failure.
        let failing_test = "FAIL src/greet.test.ts\n  greet › says hi\n    expected 'hi', got 'hello'\nTests: 1 failed, 6 passed\nExit code 1";
        let mut streak = Vec::new();
        for cmd in [
            "npm test",
            "npx jest greet",
            "node --test",
            "yarn test",
            "pnpm test",
        ] {
            streak = extend_streak(&streak, &turn(1, &[(cmd, failing_test)]));
        }
        assert!(broken(&streak).is_none());
        // A long log that happens to name the sandbox is a log, not a refusal.
        let log = "running 3 tests\ntest sandbox::denies_write ... FAILED\ntest sandbox::allows_read ... ok\nfailures:\n  sandbox::denies_write\nExit code 101";
        assert!(!refused(&fail("cargo test sandbox", log)));
    }

    /// The production symptom: every shell command exits 1 with no output, whatever it runs.
    #[test]
    fn empty_output_exits_across_different_programs_are_a_broken_shell() {
        let mut streak = Vec::new();
        for cmd in [
            "git status",
            "ls src",
            "cd /repo && npm test",
            "echo hi",
            "cargo --version",
        ] {
            assert!(broken(&streak).is_none());
            streak = extend_streak(&streak, &turn(1, &[(cmd, "Exit code 1")]));
        }
        assert_eq!(
            broken(&streak).map(|f| f.command.as_str()),
            Some("cargo --version")
        );
        // Spawn and sandbox refusals count too.
        assert!(refused(&fail(
            "ls",
            "sandbox-exec: sandbox_apply: Operation not permitted"
        )));
        assert!(refused(&fail(
            "npm test",
            "zsh:1: command not found: npm\nExit code 127"
        )));
        assert!(refused(&fail("ls", "/bin/zsh: No such file or directory")));
        // A missing file is the command's answer, not a refusal.
        assert!(!refused(&fail(
            "cat a.txt",
            "cat: a.txt: No such file or directory"
        )));
        // Fewer than three programs: one program's trouble, not the shell's.
        let two: Vec<ShellFailure> = ["git status", "git log", "ls", "git diff", "ls -la"]
            .iter()
            .map(|c| fail(c, "Exit code 1"))
            .collect();
        assert!(broken(&two).is_none());
    }

    /// A search that finds nothing exits 1 with no output: that is an answer, not a refusal.
    #[test]
    fn a_search_with_no_match_is_not_a_refusal() {
        for cmd in [
            "grep -r foo src",
            "rg 'fn main'",
            "cargo test 2>&1 | grep FAILED",
            "test -f Cargo.lock",
        ] {
            assert!(!refused(&fail(cmd, "Exit code 1")), "{cmd}");
        }
        assert!(refused(&fail("ls src", "Exit code 1")));
    }

    /// Git subcommands that answer with their exit code alone are silent only in that form:
    /// other git commands failing with no output still read as refused.
    #[test]
    fn exit_code_answers_are_silent_and_other_git_failures_are_not() {
        for cmd in [
            "git diff --quiet",
            "git diff --quiet HEAD -- src",
            "git diff --exit-code",
            "git -C /repo diff --quiet",
            "git grep -n needle",
            "git merge-base --is-ancestor main HEAD",
            "cd /repo && git merge-base --is-ancestor a b",
            "pgrep -f server",
            "cargo build 2>&1 | git grep foo",
            "git -C '/path/with spaces' diff --quiet",
            "git -C \"/path/with spaces\" grep foo",
            "git -C /path/with\\ spaces diff --quiet",
            "cd '/dir/a && b' && grep foo bar",
            "cd '/dir/a && b' && grep foo bar && git diff --quiet",
        ] {
            assert!(!refused(&fail(cmd, "Exit code 1")), "{cmd}");
        }
        for cmd in [
            "git status",
            "git diff",
            "git diff HEAD",
            "git push",
            "git commit -m 'grep --quiet'",
            "git merge-base main HEAD",
            "git",
            "git -C /repo",
            "git diff -- --quiet",
            "git diff HEAD -- --exit-code",
            "git merge-base a b -- --is-ancestor",
            "git -- diff --quiet",
            "git -- grep foo",
            "git diff -S 'a --quiet b'",
            "git diff -G \"foo --exit-code bar\"",
        ] {
            assert!(refused(&fail(cmd, "Exit code 1")), "{cmd}");
        }
    }

    /// The `&` of a redirection is not a separator; `&&`, `||`, `;`, `|` and a background `&`
    /// are.
    #[test]
    fn the_exit_program_splits_at_separators_not_at_redirections() {
        assert_eq!(exit_program("foo bar 2>&1"), "foo");
        assert_eq!(exit_program("foo >&2"), "foo");
        assert_eq!(exit_program("foo 1>&2 2>/dev/null"), "foo");
        assert_eq!(exit_program("foo &>out.log"), "foo");
        assert_eq!(exit_program("foo 0<&3"), "foo");
        assert_eq!(exit_program("a && b"), "b");
        assert_eq!(exit_program("a || b"), "b");
        assert_eq!(exit_program("a; b"), "b");
        assert_eq!(exit_program("a | b"), "b");
        assert_eq!(exit_program("a |& b"), "b");
        assert_eq!(exit_program("a & b"), "b");
        assert_eq!(exit_program("a &"), "a");
        assert_eq!(exit_program("cargo test 2>&1 | tail -n 5"), "tail");
        assert_eq!(exit_program("echo 'a | b' && grep \"x;y\" f"), "grep");
        assert_eq!(exit_program("cd /repo && npm test 2>&1"), "npm");
        assert_eq!(exit_program(""), "");
        assert_eq!(exit_program("foo &>>out.log"), "foo");
        assert_eq!(exit_program("foo 2<&1"), "foo");
        assert_eq!(exit_program("echo \"a \\\" | b\" && grep x"), "grep");
        assert_eq!(exit_program("echo a\\' | grep x"), "grep");
        assert_eq!(exit_program("make && "), "make");
        assert_eq!(exit_program("echo 'unclosed | grep x"), "echo");
        assert_eq!(exit_program("échø 'é | ü' && naïve --ß"), "naïve");
    }

    #[test]
    fn words_follow_the_shells_quotes_and_escapes() {
        assert_eq!(
            shell_words(r#"git -C '/a b' diff "x \" y" c\ d 'it'"s" """#),
            ["git", "-C", "/a b", "diff", "x \" y", "c d", "its", ""]
        );
        assert_eq!(shell_words("a 'unclosed b"), ["a", "unclosed b"]);
        assert_eq!(program("cd '/dir/a && b' && grep foo bar"), "grep");
        assert_eq!(program("FOO='a b' node x"), "node");
    }

    #[test]
    fn the_program_is_the_first_word_past_cd_assignments_and_wrappers() {
        assert_eq!(program("cargo test -p foo"), "cargo");
        assert_eq!(program("cd /repo && npm test"), "npm");
        assert_eq!(program("cd a; cd b && FOO=1 BAR=2 node --test"), "node");
        assert_eq!(
            program("sudo env X=1 /usr/bin/python3 -m pytest"),
            "python3"
        );
        assert_eq!(program("cd /repo"), "cd");
        assert_eq!(program(""), "");
    }

    #[test]
    fn closed_npmrc_produces_plain_message_and_ignores_ordinary_failures() {
        // Without `npmrc_closed` (other driver, or no `~/.npmrc`), never triggers.
        let other_driver = turn(
            1,
            &[(
                "pnpm install",
                "ERR_PNPM_FETCH_401 GET https://registry.example.test/pkg: Unauthorized - 401",
            )],
        );
        assert!(closed_npmrc(&other_driver).is_none());

        let mut auth = other_driver;
        auth.npmrc_closed = true;
        let seen = closed_npmrc(&auth).expect("should match 401 pnpm install when npmrc_closed");
        let msg = npmrc_question(seen);
        assert!(msg.contains("~/.npmrc"), "{msg}");
        assert!(msg.contains("may be because"), "{msg}");
        assert!(msg.contains("pnpm install"), "{msg}");
        assert!(msg.contains("project folder"), "{msg}");
        assert!(msg.contains("Try again"), "{msg}");

        let mut ordinary = turn(
            1,
            &[(
                "npm install nonexistent-pkg",
                "npm error code E404\nnpm error 404 Not Found",
            )],
        );
        ordinary.npmrc_closed = true;
        assert!(closed_npmrc(&ordinary).is_none());

        let mut test_401 = turn(
            1,
            &[(
                "npm test",
                "FAIL test/api.test.js: expected 401 Unauthorized\nnpm ERR! code E401",
            )],
        );
        test_401.npmrc_closed = true;
        assert!(closed_npmrc(&test_401).is_none());
    }
}
