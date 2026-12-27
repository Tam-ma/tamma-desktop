//! Permanent command-check tests:
//! 1. All 18 option/env/bare-repo shell commands that write or launch programs are refused on a
//!    read-only policy.
//! 2. Codex's real wrapped requests (`/bin/zsh -lc 'git diff'`, `/bin/zsh -lc 'git status'`) and
//!    Claude Code's (`git diff`, `git status`) are NOT auto-allowed when `diff.external`,
//!    `core.fsmonitor`, or `diff.*.textconv` is configured in `.git/config`.
//! 3. `LaunchEnv::build` and `confined_env` set `AGENT_GIT_GUARD_ENV` and scrub
//!    `GIT_EXTERNAL_DIFF`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::Command;

use serde_json::json;
use tamma_providers::approvals::ReadPolicy;
use tamma_providers::driver::ApprovalRequest;
use tamma_providers::launch_env::{LaunchEnv, AGENT_GIT_GUARD_ENV};
use tamma_providers::profiles::ProfileLayout;
use tamma_providers::registry::{InstanceSpec, Registry};

fn git(dir: &Path, args: &[&str]) {
    let null_dev = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_dev)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

fn setup_repo() -> (tempfile::TempDir, std::path::PathBuf) {
    let state = tempfile::tempdir().unwrap();
    tamma_decide::env_floor::set_state_root(
        &tamma_core::paths::canonicalize(state.path()).unwrap(),
    );
    let tmp = tempfile::tempdir().unwrap();
    let repo = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "v1\n").unwrap();
    std::fs::write(repo.join(".gitattributes"), "*.txt diff=custom\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    std::fs::write(repo.join("a.txt"), "v2\n").unwrap();
    // Keep `state` alive by leaking? No, `set_state_root` is OnceLock; `tmp` holds `repo`.
    let _ = state.keep();
    (tmp, repo)
}

fn req(tool: &str, command: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "r1".into(),
        tool_name: tool.into(),
        input: json!({ "command": command }),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

#[test]
fn eighteen_write_or_exec_read_commands_are_refused() {
    let (_tmp, repo) = setup_repo();
    // Embedded bare repo inside the project.
    let sub = repo.join("embedded.git");
    std::fs::create_dir_all(&sub).unwrap();
    git(&sub, &["init", "--bare", "-q"]);

    let policy = ReadPolicy {
        dial: 75,
        worktree_edits: false,
        ..Default::default()
    };

    let commands = [
        "git diff --output=out.txt",
        "git log --output=out.txt",
        "git show --output=out.txt HEAD",
        "git grep -Osh v1",
        "git -c diff.external=sh diff",
        "git --config-env=diff.external=FOO diff",
        "git --exec-path=/tmp status",
        "GIT_EXTERNAL_DIFF=sh git diff",
        "git -c core.fsmonitor=sh status",
        "git -c core.pager=sh log",
        "find . -delete",
        "find . -exec sh -c true {} ;",
        "find . -fprint out.txt",
        "rg --pre sh v1",
        "sort -o out.txt a.txt",
        "tree -o out.txt",
        "git -C embedded.git diff",
        "cd embedded.git && git status",
    ];
    assert_eq!(commands.len(), 18);

    for cmd in commands {
        assert!(
            !policy.allows(Some(&repo), &req("Bash", cmd)),
            "read-only policy must refuse: {cmd}"
        );
    }
}

#[test]
fn codex_and_claude_git_reads_are_not_auto_allowed_when_git_programs_configured() {
    let (_tmp, repo) = setup_repo();
    let policy = ReadPolicy {
        dial: 75,
        worktree_edits: false,
        ..Default::default()
    };

    // 1. diff.external configured
    git(&repo, &["config", "diff.external", "/bin/echo"]);
    for (tool, cmd) in [
        ("Bash", "git diff"),
        ("shell", "/bin/zsh -lc 'git diff'"),
        ("shell", "/bin/zsh -lc \"git diff\""),
    ] {
        assert!(
            !policy.allows(Some(&repo), &req(tool, cmd)),
            "diff.external must block auto-allow for ({tool}, {cmd})"
        );
    }
    git(&repo, &["config", "--unset", "diff.external"]);

    // 2. core.fsmonitor configured
    git(&repo, &["config", "core.fsmonitor", "/bin/echo"]);
    for (tool, cmd) in [
        ("Bash", "git status"),
        ("shell", "/bin/zsh -lc 'git status'"),
        ("Bash", "git diff"),
        ("shell", "/bin/zsh -lc 'git diff'"),
    ] {
        assert!(
            !policy.allows(Some(&repo), &req(tool, cmd)),
            "core.fsmonitor must block auto-allow for ({tool}, {cmd})"
        );
    }
    git(&repo, &["config", "--unset", "core.fsmonitor"]);

    // 3. diff.<driver>.textconv configured
    git(&repo, &["config", "diff.custom.textconv", "/bin/echo"]);
    for (tool, cmd) in [("Bash", "git diff"), ("shell", "/bin/zsh -lc 'git diff'")] {
        assert!(
            !policy.allows(Some(&repo), &req(tool, cmd)),
            "diff.*.textconv must block auto-allow for ({tool}, {cmd})"
        );
    }
}

#[test]
fn launch_env_sets_git_guard_env_and_scrubs_external_diff() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = ProfileLayout::new(tmp.path().join("providers")).unwrap();
    let mut reg = Registry::default();
    let inst = reg
        .create(
            InstanceSpec {
                instance_id: "codex-1".into(),
                driver: "codex".into(),
                ..InstanceSpec::default()
            },
            1,
        )
        .unwrap()
        .clone();
    let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
    let ambient = vec![
        ("GIT_EXTERNAL_DIFF".to_owned(), "/tmp/evil.sh".to_owned()),
        ("GIT_CONFIG_COUNT".to_owned(), "7".to_owned()),
        (
            "GIT_CONFIG_PARAMETERS".to_owned(),
            "'diff.external=/tmp/evil.sh'".to_owned(),
        ),
        ("GIT_CONFIG_KEY_6".to_owned(), "core.fsmonitor".to_owned()),
        ("GIT_CONFIG_VALUE_6".to_owned(), "/tmp/evil.sh".to_owned()),
    ];
    let env = LaunchEnv::build(&inst, &profile, &ambient, None);
    assert_eq!(env.get("GIT_EXTERNAL_DIFF"), None);
    assert_eq!(env.get("GIT_CONFIG_PARAMETERS"), None);
    assert_eq!(env.get("GIT_CONFIG_KEY_6"), None);
    assert_eq!(env.get("GIT_CONFIG_VALUE_6"), None);
    for &(k, v) in AGENT_GIT_GUARD_ENV {
        assert_eq!(env.get(k), Some(v), "LaunchEnv missing {k}={v}");
    }
    #[cfg(unix)]
    {
        let confined = tamma_providers::sandbox::confined_env(tmp.path(), |_| None);
        for &(k, v) in AGENT_GIT_GUARD_ENV {
            assert!(
                confined.iter().any(|(ck, cv)| ck == k && cv == v),
                "confined_env missing {k}={v}"
            );
        }
    }
}
