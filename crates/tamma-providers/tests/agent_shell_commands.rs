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
use std::time::Duration;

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
    let Some(turn) = Turn::start(false) else {
        return;
    };
    claude_shaped_commands_run_and_return_output(&turn);
    a_failing_command_still_reports_its_own_exit_code(&turn);
    a_turn_without_the_local_server_setting_changes_nothing(&turn);
    if turn.local_server_reach == tamma_sandbox::LocalServerReach::HostLoopback {
        let Some(open) = Turn::start(true) else {
            return;
        };
        only_a_ticketed_command_runs_a_local_test_server(&open);
        a_background_child_never_holds_up_a_watched_command(&open);
    } else {
        assert!(
            !(required() && cfg!(target_os = "macos")),
            "TAMMA_SANDBOX_REQUIRE_VERIFIED=1 on macOS, but no local test server to check"
        );
    }
    if std::env::var_os("TAMMA_E2E_CLAUDE").is_some() {
        a_real_claude_turn_runs_a_shell_command(&turn);
    }
    println!("agent_shell_commands: ok");
}

/// `TAMMA_SANDBOX_REQUIRE_VERIFIED=1`: what this host can't check fails instead of skipping.
fn required() -> bool {
    std::env::var_os("TAMMA_SANDBOX_REQUIRE_VERIFIED").is_some_and(|v| v == "1")
}

struct Turn {
    _dir: tempfile::TempDir,
    run: PathBuf,
    outside: PathBuf,
    launcher: LauncherGuard,
    local_server_reach: tamma_sandbox::LocalServerReach,
}

impl Turn {
    fn start(local_server: bool) -> Option<Self> {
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
                // CI's macOS job sets it: there a missing sandbox is a failure, not a skip.
                assert!(
                    !required(),
                    "TAMMA_SANDBOX_REQUIRE_VERIFIED=1 but no sandbox backend: {reason}"
                );
                eprintln!("agent_shell_commands: no sandbox backend on this host ({reason})");
                return None;
            }
        };
        let (policy, read_only) = sandbox.build_policy(&run, &scratch).unwrap();
        if cfg!(not(unix)) {
            return None;
        }
        sandbox.verify_turn(&policy).unwrap();
        let launcher = sandbox
            .prepare_launcher(&policy, &read_only, None, local_server)
            .unwrap();
        assert_eq!(launcher.scratch(), scratch.as_path());
        assert_eq!(launcher.local_server().is_some(), local_server);
        Some(Self {
            _dir: dir,
            run,
            outside,
            launcher,
            local_server_reach: sandbox.local_server(),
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
        // Claude Code (2.1.x) quotes the command for `eval '...'`, writing each `'` as `'"'"'`.
        let inner = inner.replace('\'', r#"'"'"'"#);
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

/// A test that runs a server on a port the kernel picks, the way the roombook and gridcalc
/// tests do (`server.listen(0)`), with python3 standing in for Node. One plain command with no
/// quote, like a confirmed test command; [`write_server`] puts the script in a folder.
const SERVER_TEST: &str = "python3 serve.py";

fn write_server(dir: &Path) {
    std::fs::write(
        dir.join("serve.py"),
        "import socket\n\
         s = socket.socket(); s.bind(('127.0.0.1', 0)); s.listen(1)\n\
         c = socket.create_connection(('127.0.0.1', s.getsockname()[1]), 2)\n\
         print('served')\n",
    )
    .unwrap();
}

fn a_turn_without_the_local_server_setting_changes_nothing(turn: &Turn) {
    write_server(&turn.run);
    let cwd_file = turn.launcher.scratch().join("claude-off-cwd");
    let command = turn.claude_command(SERVER_TEST, &cwd_file);
    let (code, stdout, stderr) = turn.shell(Some("/bin/zsh"), &command);
    if turn.local_server_reach == tamma_sandbox::LocalServerReach::HostLoopback {
        assert_ne!(code, 0, "{stdout}");
        // Today's behaviour exactly: no note, nothing recorded.
        assert!(!stderr.contains("tamma: the sandbox refused"), "{stderr}");
    }
}

/// Writes a ticket as Tamma does: an owner-only file named by the nonce, holding the SHA-256 (hex)
/// of the one command it is for.
fn write_ticket(dir: &Path, nonce: &str, command: &str) {
    use sha2::{Digest, Sha256};
    let path = dir.join(nonce);
    std::fs::write(&path, hex::encode(Sha256::digest(command.as_bytes()))).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
}

fn only_a_ticketed_command_runs_a_local_test_server(turn: &Turn) {
    write_server(&turn.run);
    let files = turn.launcher.local_server().unwrap().clone();
    let cwd_file = turn.launcher.scratch().join("claude-ls-cwd");
    // 1. No ticket: the listen is refused, the agent hears why, and Tamma records it.
    let (code, stdout, stderr) = turn.shell(
        Some("/bin/zsh"),
        &turn.claude_command(SERVER_TEST, &cwd_file),
    );
    assert_ne!(code, 0, "{stdout}");
    assert!(
        stderr.contains(tamma_providers::sandbox::LOCAL_SERVER_REFUSED_NOTE),
        "{stderr}"
    );
    assert!(files.refused_marker.is_file());
    // 2. A ticket Tamma wrote: that one command runs its server.
    let ticket = "0123456789abcdef0123456789abcdef".replace('0', "a");
    write_ticket(&files.tickets_dir, &ticket, SERVER_TEST);
    let ticketed = tamma_providers::sandbox::with_local_server_ticket(SERVER_TEST, &ticket);
    let (code, stdout, stderr) =
        turn.shell(Some("/bin/zsh"), &turn.claude_command(&ticketed, &cwd_file));
    assert_eq!((code, stdout.as_str()), (0, "served\n"), "{stderr}");
    assert!(!files.tickets_dir.join(&ticket).exists(), "redeemed");
    // 3. The same ticket again, or a forged one: refused as before.
    for forged in [ticket.clone(), ticket.replace('a', "b")] {
        let again = tamma_providers::sandbox::with_local_server_ticket(SERVER_TEST, &forged);
        let (code, _, stderr) =
            turn.shell(Some("/bin/zsh"), &turn.claude_command(&again, &cwd_file));
        assert_ne!(code, 0, "{stderr}");
    }
    // 4. A valid ticket on another command: refused, whether the server comes after the
    //    approved command or the ticket is only echoed in front of the server.
    for (i, attack) in [
        format!(
            "{} ; {SERVER_TEST}",
            tamma_providers::sandbox::with_local_server_ticket("true", "NONCE")
        ),
        format!(
            "echo {} ; {SERVER_TEST}",
            tamma_providers::sandbox::with_local_server_ticket("true", "NONCE")
        ),
    ]
    .iter()
    .enumerate()
    {
        let nonce = ticket.replace('a', &format!("{}", i + 5));
        write_ticket(&files.tickets_dir, &nonce, "true");
        let attack = attack.replace("NONCE", &nonce);
        let (code, stdout, stderr) =
            turn.shell(Some("/bin/zsh"), &turn.claude_command(&attack, &cwd_file));
        assert_ne!(
            (code, stdout.as_str()),
            (0, "served\n"),
            "{attack}: {stderr}"
        );
        assert!(
            stderr.contains(tamma_providers::sandbox::LOCAL_SERVER_REFUSED_NOTE),
            "{attack}: {stderr}"
        );
    }
    // 5. A ticket from a subfolder of the run is spent but not honoured: the server script is
    //    there too, so only the run-folder check refuses it. The same launch from the run
    //    folder, with a fresh ticket, serves.
    let sub = turn.run.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    write_server(&sub);
    let from = |dir: &Path, nonce: &str| {
        write_ticket(&files.tickets_dir, nonce, SERVER_TEST);
        let out = Command::new(turn.launcher.script_path())
            .arg(turn.claude_command(
                &tamma_providers::sandbox::with_local_server_ticket(SERVER_TEST, nonce),
                &cwd_file,
            ))
            .current_dir(dir)
            .env("SHELL", "/bin/zsh")
            .output()
            .unwrap();
        assert!(!files.tickets_dir.join(nonce).exists(), "spent");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (code, stdout, stderr) = from(&sub, &ticket.replace('a', "c"));
    assert_ne!(code, Some(0), "{stdout}");
    assert!(
        stderr.contains(tamma_providers::sandbox::LOCAL_SERVER_REFUSED_NOTE),
        "{stderr}"
    );
    let (code, stdout, stderr) = from(&turn.run, &ticket.replace('a', "e"));
    assert_eq!((code, stdout.as_str()), (Some(0), "served\n"), "{stderr}");
    // 6. The file limits hold for the ticketed command, and it can't create links.
    let ticket3 = ticket.replace('a', "d");
    write_ticket(&files.tickets_dir, &ticket3, "ln -s /etc l");
    let (code, _, _) = turn.shell(
        Some("/bin/zsh"),
        &turn.claude_command(
            &tamma_providers::sandbox::with_local_server_ticket("ln -s /etc l", &ticket3),
            &cwd_file,
        ),
    );
    assert_ne!(code, 0);
    assert!(std::fs::symlink_metadata(turn.run.join("l")).is_err());
}

/// A watched command (its turn could get a local test server, it has no ticket) returns as soon as
/// it ends, even when it leaves a child running that holds its stderr; that child's later stderr
/// still arrives.
fn a_background_child_never_holds_up_a_watched_command(turn: &Turn) {
    let cwd_file = turn.launcher.scratch().join("claude-bg-cwd");
    let out = turn.outside.join("bg-stdout");
    let err = turn.outside.join("bg-stderr");
    let started = std::time::Instant::now();
    let status = Command::new(turn.launcher.script_path())
        .arg(turn.claude_command(
            "(sleep 3; echo late >&2) >/dev/null & echo started",
            &cwd_file,
        ))
        .current_dir(&turn.run)
        .env("SHELL", "/bin/zsh")
        .stdout(std::fs::File::create(&out).unwrap())
        .stderr(std::fs::File::create(&err).unwrap())
        .status()
        .unwrap();
    let took = started.elapsed();
    assert!(status.success());
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "started\n");
    assert!(took < Duration::from_secs(2), "held up for {took:?}");
    // The child's stderr outlives the launcher.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !std::fs::read_to_string(&err).unwrap().contains("late") {
        assert!(
            std::time::Instant::now() < deadline,
            "the child's stderr was lost"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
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
