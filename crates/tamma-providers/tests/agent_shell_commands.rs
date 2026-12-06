//! An agent's shell commands must run inside Tamma's command sandbox and return their output.
//!
//! Drives the real per-turn `CLAUDE_CODE_SHELL_PREFIX` launcher script, which re-executes this
//! binary as `tamma-sandbox-exec` (the daemon's entry point) under the host's OS sandbox.
//!
//! Regression for v0.1.40/v0.1.41 on macOS: every agent Bash call exited 1 with no output.
//! Claude Code hands the prefix one string that starts with `source <shell snapshot> || true`
//! and ends with `pwd -P >| <tmpdir>/claude-*-cwd`. The launcher ran it with POSIX `/bin/sh`,
//! where a failing `source` is fatal, and the default `/tmp` cwd file is not writable inside
//! the sandbox.
//!
//! Set `TAMMA_E2E_CLAUDE=1` to also run a real Claude Code turn through the launcher, and
//! `TAMMA_E2E_TAMMAD=<path>` to confine commands with a built `tammad` instead of this binary.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use tamma_providers::sandbox::{
    CommandSandbox, LauncherGuard, CLAUDE_SHELL_PREFIX_ENV, CLAUDE_TMPDIR_ENV,
};
use tamma_sandbox::{probe, SandboxConfig};

fn main() {
    use tamma_providers::sandbox::{exec_main, EXEC_MARKER};
    let mode = std::env::args_os().nth(1);
    if mode.as_deref() == Some(OsStr::new(EXEC_MARKER)) {
        std::process::exit(exec_main());
    }
    if mode.as_deref() == Some(OsStr::new(probe::MARKER)) {
        std::process::exit(probe::main());
    }
    let Some(turn) = Turn::start() else {
        return;
    };
    claude_shaped_commands_run_and_return_output(&turn);
    a_failing_command_still_reports_its_own_exit_code(&turn);
    if std::env::var_os("TAMMA_E2E_CLAUDE").is_some() {
        a_real_claude_turn_runs_a_shell_command(&turn);
    }
    println!("agent_shell_commands: ok");
}

struct Turn {
    _dir: tempfile::TempDir,
    run: PathBuf,
    outside: PathBuf,
    launcher: LauncherGuard,
}

impl Turn {
    fn start() -> Option<Self> {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let home = base.join("home");
        let state = home.join(".tamma");
        let run = home.join("project");
        let scratch = state.join("scratch");
        // Stands in for the person's real `~/.claude`, which the sandbox does not expose.
        let outside = base.join("real-home");
        for d in [&run, &scratch, &outside.join(".claude/shell-snapshots")] {
            std::fs::create_dir_all(d).unwrap();
        }
        let config = SandboxConfig {
            probe: std::env::var_os("TAMMA_E2E_TAMMAD")
                .map_or_else(|| std::env::current_exe().unwrap(), PathBuf::from)
                .canonicalize()
                .unwrap(),
            state_root: state,
            home,
        };
        let sandbox = match CommandSandbox::start(config) {
            Ok(s) => Arc::new(s),
            Err(reason) => {
                eprintln!("agent_shell_commands: no sandbox backend on this host ({reason})");
                return None;
            }
        };
        let (policy, read_only) = sandbox.build_policy(&run, &scratch).unwrap();
        if cfg!(not(unix)) {
            return None;
        }
        sandbox.verify_turn(&policy).unwrap();
        let launcher = sandbox.prepare_launcher(&policy, &read_only, None).unwrap();
        assert_eq!(launcher.scratch(), scratch.as_path());
        Some(Self {
            _dir: dir,
            run,
            outside,
            launcher,
        })
    }

    /// Runs `command` the way Claude Code does: `<prefix> "<one string>"` from the project.
    fn shell(&self, shell_env: Option<&str>, command: &str) -> (i32, String, String) {
        let mut cmd = Command::new(self.launcher.script_path());
        cmd.arg(command).current_dir(&self.run);
        match shell_env {
            Some(s) => cmd.env("SHELL", s),
            None => cmd.env_remove("SHELL"),
        };
        let out = cmd.output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// The exact shape Claude Code 2.1.x passes to `CLAUDE_CODE_SHELL_PREFIX`.
    fn claude_command(&self, inner: &str, cwd_file: &Path) -> String {
        let snapshot = self
            .outside
            .join(".claude/shell-snapshots/snapshot-zsh-1-test.sh");
        std::fs::write(&snapshot, "alias ll='ls -l'\nsetopt NO_BEEP\n").unwrap();
        format!(
            "source {} 2>/dev/null || true && {{ \\builtin shopt -u extglob || \\builtin setopt \
             NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES \
             NO_EQUALS; }} >/dev/null 2>&1 || true && {{ \\builtin unalias -- 'which'; \\builtin \
             unset -f -- 'which'; }} >/dev/null 2>&1 || true && eval '{inner}' < /dev/null && \
             pwd -P >| {}",
            snapshot.display(),
            cwd_file.display()
        )
    }
}

fn claude_shaped_commands_run_and_return_output(turn: &Turn) {
    let shells: [Option<&str>; 4] = [
        Some("/bin/zsh"),
        Some("/bin/bash"),
        None,
        Some("/opt/x/fish"),
    ];
    for (i, shell) in shells.into_iter().enumerate() {
        let cwd_file = turn.launcher.scratch().join(format!("claude-{i}-cwd"));
        let command = turn.claude_command("echo hi-from-agent && echo second-line", &cwd_file);
        let (code, stdout, stderr) = turn.shell(shell, &command);
        assert_eq!(
            code, 0,
            "SHELL={shell:?}: a Claude-shaped command must succeed; stdout={stdout:?} stderr={stderr:?}"
        );
        assert_eq!(stdout, "hi-from-agent\nsecond-line\n", "SHELL={shell:?}");
        let recorded = std::fs::read_to_string(&cwd_file).unwrap();
        assert_eq!(
            Path::new(recorded.trim()),
            turn.run.as_path(),
            "SHELL={shell:?}"
        );
    }
    #[cfg(target_os = "macos")]
    {
        // Why the cwd file must live in the turn's scratch folder: `/tmp` is not writable here.
        let (code, _, _) = turn.shell(None, "pwd -P >| /tmp/tamma-agent-shell-test-cwd");
        assert_ne!(code, 0, "the sandbox must keep denying writes to /tmp");
    }
}

fn a_failing_command_still_reports_its_own_exit_code(turn: &Turn) {
    let cwd_file = turn.launcher.scratch().join("claude-fail-cwd");
    let command = turn.claude_command("echo before-failure; exit 7", &cwd_file);
    let (code, stdout, _) = turn.shell(Some("/bin/zsh"), &command);
    assert_eq!(code, 7);
    assert_eq!(stdout, "before-failure\n");
}

fn a_real_claude_turn_runs_a_shell_command(turn: &Turn) {
    let claude = std::env::var_os("TAMMA_E2E_CLAUDE_BIN").unwrap_or_else(|| "claude".into());
    let marker = format!("tamma-e2e-{}", std::process::id());
    let out = Command::new(&claude)
        .args([
            "-p",
            &format!(
                "Use the Bash tool exactly once to run this command, exactly as written between \
                 the backticks: `echo {marker} && pwd`\nThen reply with ONLY the exact tool \
                 output, or ERROR:<text> if the tool failed."
            ),
            "--allowedTools",
            "Bash",
            "--output-format",
            "text",
            "--max-turns",
            "4",
        ])
        .current_dir(&turn.run)
        .env(CLAUDE_SHELL_PREFIX_ENV, turn.launcher.script_path())
        .env(CLAUDE_TMPDIR_ENV, turn.launcher.scratch())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "claude failed: {text}");
    assert!(
        text.contains(&marker),
        "the agent's command output was lost: {text}"
    );
    assert!(!text.contains("ERROR:"), "{text}");
    // The wrapper writes the seen marker only after confining a command.
    let seen = std::fs::read(turn.launcher.seen_marker()).unwrap();
    assert!(
        !seen.is_empty(),
        "the command did not go through the sandbox wrapper"
    );
}
