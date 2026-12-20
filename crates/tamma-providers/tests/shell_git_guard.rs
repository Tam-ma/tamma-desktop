//! Repo-hygiene PR 5: a shell `git commit` / `git push` a person allowed runs only after the
//! same name-only secret check as `tamma_git_commit` / `tamma_git_push`, in real repositories.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;
use tamma_decide::matrix::InheritedEnv;
use tamma_providers::driver::{ApprovalDecision, ApprovalRequest};
use tamma_providers::shell_git_guard::{
    check as guard_check, check_request as guard_check_request, steer as guard_steer, Blocked,
};

/// The guard as a shell with no inherited `GIT_…` variable sees it.
fn check(command: &str, cwd: Option<&Path>) -> Result<(), Blocked> {
    guard_check(command, cwd, &InheritedEnv::empty_known())
}

fn check_request(root: Option<&Path>, req: &ApprovalRequest) -> Result<(), Blocked> {
    guard_check_request(root, req, &InheritedEnv::empty_known())
}

fn steer(decision: ApprovalDecision, req: &ApprovalRequest) -> ApprovalDecision {
    guard_steer(decision, req, &InheritedEnv::empty_known())
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args([
            "-c",
            "user.email=dev@example.invalid",
            "-c",
            "user.name=dev",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed with {}",
        args[0],
        out.status
    );
}

struct Repo {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    remote: PathBuf,
}

/// A checkout on `feature` with one pushed commit, and a bare remote whose default is `main`.
fn repo() -> Repo {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let dir = base.join("wt");
    let remote = base.join("remote.git");
    std::fs::create_dir_all(&dir).unwrap();
    git(&base, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
    git(&dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("README.md"), "x\n").unwrap();
    std::fs::write(dir.join(".gitignore"), "ignored.env\n").unwrap();
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-qm", "base"]);
    git(&dir, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&dir, &["push", "-q", "origin", "main"]);
    git(&dir, &["checkout", "-qb", "feature"]);
    Repo {
        _tmp: tmp,
        dir,
        remote,
    }
}

#[test]
fn an_allowed_shell_commit_with_a_staged_env_file_is_blocked() {
    let r = repo();
    std::fs::write(r.dir.join(".env"), "TOKEN=x\n").unwrap();
    git(&r.dir, &["add", ".env"]);
    for cmd in [
        "git commit -m 'add config'",
        "git commit -qam wip",
        "git -C . commit -m x",
        "git -c user.name=x commit -m x",
        "bash -c 'git commit -m x'",
        "bash -c -- 'git commit -m x'",
        "sh -c -e 'git commit -m x'",
        "bash -c - 'git commit -m x'",
        "sh -c - 'git commit -m x'",
        "env EXAMPLE=1 bash -c -- 'git commit -m x'",
        "env EXAMPLE=1 sh -c -e 'git commit -m x'",
        "GIT.EXE --no-advice --no-lazy-fetch commit -m x",
        "GIT-COMMIT.EXE -m x",
    ] {
        assert!(matches!(
            check(cmd, Some(&r.dir)),
            Err(Blocked::SecretStaged(1))
        ));
    }
    // Unstaging and ignoring it clears the commit.
    git(&r.dir, &["rm", "-q", "--cached", ".env"]);
    std::fs::write(r.dir.join(".gitignore"), "ignored.env\n.env\n").unwrap();
    git(&r.dir, &["add", ".gitignore"]);
    assert!(check("git commit -m 'ignore env'", Some(&r.dir)).is_ok());
}

#[test]
fn add_all_then_commit_counts_untracked_files_that_are_not_ignored() {
    let r = repo();
    std::fs::write(r.dir.join("app.js"), "1\n").unwrap();
    assert!(check("git add -A && git commit -m x", Some(&r.dir)).is_ok());
    // An ignored secret file never reaches a commit.
    std::fs::write(r.dir.join("ignored.env"), "TOKEN=x\n").unwrap();
    assert!(check("git add -A && git commit -m x", Some(&r.dir)).is_ok());
    // One that isn't ignored would be staged by `git add -A` before the commit.
    std::fs::create_dir_all(r.dir.join("config")).unwrap();
    std::fs::write(r.dir.join("config/.env.production"), "TOKEN=x\n").unwrap();
    assert!(matches!(
        check("git add -A && git commit -m x", Some(&r.dir)),
        Err(Blocked::SecretStaged(1))
    ));
}

#[test]
fn a_push_whose_commits_add_a_secret_file_is_blocked() {
    let r = repo();
    std::fs::write(r.dir.join("app.js"), "1\n").unwrap();
    git(&r.dir, &["add", "app.js"]);
    git(&r.dir, &["commit", "-qm", "app"]);
    for cmd in [
        "git push",
        "git push -u origin feature",
        "git push origin HEAD",
        "git push origin feature:refs/heads/feature",
    ] {
        assert!(check(cmd, Some(&r.dir)).is_ok());
    }
    std::fs::write(r.dir.join("id_rsa"), "key\n").unwrap();
    git(&r.dir, &["add", "id_rsa"]);
    git(&r.dir, &["commit", "-qm", "key"]);
    std::fs::remove_file(r.dir.join("id_rsa")).unwrap();
    git(&r.dir, &["commit", "-qam", "remove key"]);
    for cmd in [
        "git push",
        "git push -u origin feature",
        "git push origin HEAD:main",
        "git -C . push origin feature",
    ] {
        assert!(matches!(
            check(cmd, Some(&r.dir)),
            Err(Blocked::SecretPushed(1))
        ));
    }
    // Commits the remote already has are not sent again.
    Command::new("git")
        .args(["push", "-q", "origin", "feature"])
        .current_dir(&r.dir)
        .status()
        .unwrap();
    assert!(r.remote.join("refs/heads/feature").exists() || r.remote.join("packed-refs").exists());
    assert!(check("git push origin feature", Some(&r.dir)).is_ok());
}

#[test]
fn a_commit_started_in_a_subdirectory_checks_the_entire_checkout() {
    let r = repo();
    std::fs::create_dir(r.dir.join("app")).unwrap();
    git(&r.dir, &["config", "diff.relative", "true"]);
    std::fs::write(r.dir.join(".env"), "fixture\n").unwrap();
    assert!(matches!(
        check("cd app && git add -A && git commit -m x", Some(&r.dir)),
        Err(Blocked::SecretStaged(1))
    ));

    git(&r.dir, &["add", ".env"]);
    git(&r.dir, &["commit", "-qm", "fixture base"]);
    std::fs::write(r.dir.join(".env"), "changed fixture\n").unwrap();
    assert!(matches!(
        check("git -C app commit -am x", Some(&r.dir)),
        Err(Blocked::SecretStaged(1))
    ));
}

#[test]
fn approved_checks_fail_closed_on_history_grafts() {
    let r = repo();
    let grafts = r.dir.join(".git/info/grafts");
    std::fs::write(&grafts, "").unwrap();
    assert!(check("git push origin feature", Some(&r.dir)).is_ok());
    std::fs::write(grafts, "fixture\n").unwrap();
    for command in ["git commit -m x", "git push origin feature"] {
        assert!(matches!(
            check(command, Some(&r.dir)),
            Err(Blocked::CheckFailed)
        ));
    }
}

#[test]
fn push_checks_use_the_effective_push_configuration() {
    let r = repo();
    for (key, value) in [
        ("push.followTags", "false"),
        ("push.recurseSubmodules", "no"),
        ("remote.origin.mirror", "false"),
    ] {
        git(&r.dir, &["config", key, value]);
    }
    assert!(check("git push origin", Some(&r.dir)).is_ok());
    git(&r.dir, &["config", "push.default", "matching"]);
    git(&r.dir, &["config", "remote.origin.push", ":"]);
    git(&r.dir, &["config", "remote.pushDefault", "other"]);
    assert!(check("git push origin feature", Some(&r.dir)).is_ok());
    for command in ["git push", "git push origin"] {
        assert!(matches!(
            check(command, Some(&r.dir)),
            Err(Blocked::CheckFailed)
        ));
    }
    for (key, value) in [
        ("push.followTags", "true"),
        ("push.recurseSubmodules", "on-demand"),
        ("remote.origin.mirror", "true"),
    ] {
        git(&r.dir, &["config", key, value]);
        assert!(matches!(
            check("git push origin feature", Some(&r.dir)),
            Err(Blocked::CheckFailed)
        ));
        git(&r.dir, &["config", "--unset", key]);
    }
}

#[test]
fn a_null_request_cwd_uses_the_turn_root() {
    let r = repo();
    let mut req = bash("git commit -m x");
    req.input["cwd"] = serde_json::Value::Null;
    assert!(check_request(Some(&r.dir), &req).is_ok());
}

#[test]
fn a_checkout_setting_that_names_a_program_stops_the_push_check() {
    let r = repo();
    std::fs::write(r.dir.join("app.js"), "1\n").unwrap();
    git(&r.dir, &["add", "app.js"]);
    git(&r.dir, &["commit", "-qm", "app"]);
    assert!(check("git push", Some(&r.dir)).is_ok());
    // The check's `ls-remote` runs outside the agent's sandbox, so it never starts a program
    // the checkout's own settings name (here one that would leave a mark if it ran).
    let mark = r.dir.join("ran marker");
    git(
        &r.dir,
        &[
            "config",
            "core.sshCommand",
            &format!(
                "touch {}",
                shlex::try_quote(&mark.to_string_lossy()).unwrap()
            ),
        ],
    );
    git(
        &r.dir,
        &["remote", "set-url", "origin", "ssh://example.invalid/x.git"],
    );
    assert!(matches!(
        check("git push", Some(&r.dir)),
        Err(Blocked::CheckFailed)
    ));
    assert!(!mark.exists());
    // A commit check asks no remote: it still runs, with filter drivers off.
    git(
        &r.dir,
        &[
            "config",
            "filter.x.clean",
            &format!(
                "touch {}",
                shlex::try_quote(&mark.to_string_lossy()).unwrap()
            ),
        ],
    );
    std::fs::write(r.dir.join(".gitattributes"), "*.js filter=x\n").unwrap();
    std::fs::write(r.dir.join("app.js"), "2\n").unwrap();
    assert!(check("git commit -am x", Some(&r.dir)).is_ok());
    assert!(!mark.exists());
}

#[test]
fn a_git_variable_only_the_agents_shell_inherits_fails_closed() {
    // The turn's recorded environment is what the agent's shell runs with, not this process's.
    let r = repo();
    std::fs::write(r.dir.join("app.js"), "2\n").unwrap();
    git(&r.dir, &["add", "app.js"]);
    assert!(check("git commit -m x", Some(&r.dir)).is_ok());
    for name in [
        "GIT_DIR",
        "GIT_INDEX_FILE",
        "GIT_WORK_TREE",
        "GIT_CONFIG_GLOBAL",
    ] {
        let env = InheritedEnv::from_vars([(name, "elsewhere")]);
        assert!(
            matches!(
                guard_check("git commit -m x", Some(&r.dir), &env),
                Err(Blocked::Unreadable)
            ),
            "{name}"
        );
        let req = bash("git commit -m x");
        assert!(
            matches!(
                guard_check_request(Some(&r.dir), &req, &env),
                Err(Blocked::Unreadable)
            ),
            "{name}"
        );
    }
    // A variable git reads only to name an author or open an editor changes nothing checked.
    let env = InheritedEnv::from_vars([("GIT_AUTHOR_NAME", "dev"), ("GIT_EDITOR", "true")]);
    assert!(guard_check("git commit -m x", Some(&r.dir), &env).is_ok());
}

#[test]
fn what_the_check_cannot_read_fails_closed() {
    let r = repo();
    for cmd in [
        "GIT_DIR=.git git commit -m x",
        "env GIT_INDEX_FILE=/tmp/idx git commit -m x",
        "git --git-dir=.git commit -m x",
        "git -c alias.ci=commit ci -m x",
        "git -c core.worktree=other add -A && git commit -m x",
        "git rm .gitignore && git commit -m x",
        "git mv a b && git commit -m x",
        "git fetch origin main:feature && git push origin feature",
        "git add -Af . && git commit -m x",
        "git add --force . && git commit -m x",
        "git add --f . && git commit -m x",
        "git add --fo . && git commit -m x",
        "(cd other && true) && git commit -m x",
        "true || cd other; git commit -m x",
        "git rev-parse --verify nope && cd clean_repo; git commit -m x",
        "if true; then cd other; else cd alternate; fi; git commit -m x",
        "cd symlink && cd .. && git commit -m x",
        "env -C sub -C nested git commit -m x",
        "git --attr-source HEAD commit -m x",
        "git --attr-source=HEAD commit -m x",
        "git --super-prefix dir/ commit -m x",
        "git --ambiguous status commit -m x",
        "git --unknown add commit -m x",
        "echo 'GIT-COMMIT.EXE -m x' | sh",
        "echo commit | xargs git",
        "echo --all | xargs git push",
        "echo commit | xargs -I{} git {} -m x",
        "echo 'git commit -m x' | xargs sh -c",
        "git push origin :",
        "git notes --ref review copy one two",
        "git commit-tree HEAD^{tree} -m x",
        "git update-ref refs/heads/feature HEAD",
        "git stash create",
        "git stash -u",
        "git -c core.worktree=../elsewhere commit -m x",
        "git -c push.default=matching push",
        "git commit -m x && git push",
        "git am 0001.patch",
        "npm test && git commit -m x",
        "echo x > .env && git add -A && git commit -m x",
        "git cherry-pick abc && git push",
        "cd \"$D\" && git commit -m x",
        "git push --all",
        "git push --mirror",
        "git push origin 'refs/heads/*:refs/heads/*'",
        "git push https://example.invalid/x.git feature",
        "git send-pack origin feature",
        "git push origin $BRANCH",
        "env HOME=/tmp/other git push",
    ] {
        assert!(matches!(check(cmd, Some(&r.dir)), Err(Blocked::Unreadable)));
    }
    // No folder: any commit fails closed; other commands are left alone.
    assert!(matches!(
        check("git commit -m x", None),
        Err(Blocked::Unreadable)
    ));
    assert!(check("ls", None).is_ok());
    // No remote it can reach: the push check can't run.
    git(
        &r.dir,
        &["remote", "set-url", "origin", "/nonexistent/remote.git"],
    );
    assert!(matches!(
        check("git push", Some(&r.dir)),
        Err(Blocked::CheckFailed)
    ));
    // Not a repository.
    let plain = tempfile::tempdir().unwrap();
    assert!(matches!(
        check("git commit -m x", Some(plain.path())),
        Err(Blocked::CheckFailed)
    ));
}

#[test]
fn an_alias_from_git_config_is_looked_up() {
    let r = repo();
    // No alias: an add-on program, which this check leaves alone like any other program.
    assert!(check("git frobnicate", Some(&r.dir)).is_ok());
    git(&r.dir, &["config", "alias.ci", "commit"]);
    assert!(matches!(
        check("git ci -m x", Some(&r.dir)),
        Err(Blocked::Unreadable)
    ));
    assert!(matches!(
        check("git config alias.sv commit && git sv -m x", Some(&r.dir)),
        Err(Blocked::Unreadable)
    ));
}

#[test]
fn xargs_git_templates_with_runtime_arguments_fail_closed() {
    let r = repo();
    for cmd in [
        "echo git commit -m x | xargs nice",
        "echo git commit -m x | xargs nohup",
        "echo git commit -m x | xargs time",
        "echo git commit -m x | xargs sudo",
        "echo git commit -m x | xargs command",
        "echo git commit -m x | xargs timeout 10",
        "echo git commit -m x | xargs stdbuf -o0",
        "echo git commit -m x | xargs env",
        "echo git commit -m x | xargs env A=1",
        "echo git commit -m x | xargs exec",
        "echo git | xargs -I{} env {} commit -m x",
        "echo git | xargs -I{} {} commit -m x",
        "echo git | xargs -In env ls",
        "echo git | xargs -J CMD env CMD commit -m x",
        "echo git | xargs --replace=CMD CMD commit -m x",
        "echo git | xargs --replace {} commit -m x",
        "echo x | xargs -tn 1 git commit -m",
        "echo x | xargs -0n 1 git commit -m",
        "echo x | xargs -0I {} git commit -m {}",
        "echo x | xargs -I{} -S 255 git commit -m {}",
        "echo x | xargs --process-slot-var SLOT git commit -m",
        "echo x | xargs --process-slot-var=SLOT git commit -m",
        "echo x | xargs --unknown flag git commit -m",
        "echo x | xargs -l git commit -m",
    ] {
        assert!(matches!(check(cmd, Some(&r.dir)), Err(Blocked::Unreadable)));
    }
}

#[test]
fn other_commands_are_untouched() {
    let r = repo();
    for cmd in [
        "ls",
        "git status",
        "git diff && git log -1",
        "npm test",
        "git --version",
        "git -v",
        "git --help",
        "GIT_PAGER=cat git diff",
        "GIT_PAGER=cat git log -5",
        "GIT_TERMINAL_PROMPT=0 git status",
        "(cd app && git status)",
        "cd .. && git status",
        "git -c diff.context=5 diff",
        "git --git-dir=.git status",
        "git diff --name-only | xargs grep foo",
        "git diff --name-only | xargs grep git",
        "git diff --name-only | xargs -tn 1 grep git",
        "git diff --name-only | xargs -0I {} grep git {}",
        "git diff --name-only | xargs -I{} -S 255 grep git {}",
        "git diff --name-only | xargs --process-slot-var SLOT grep git",
        "git diff --name-only | xargs --process-slot-var=SLOT grep git",
    ] {
        assert!(check(cmd, Some(&r.dir)).is_ok());
    }
}

fn bash(command: &str) -> ApprovalRequest {
    serde_json::from_value(json!({
        "request_id": "1", "tool_name": "Bash", "input": {"command": command},
    }))
    .unwrap()
}

#[test]
fn the_check_reads_git_commands_across_shell_request_shapes() {
    let r = repo();
    std::fs::write(r.dir.join(".env"), "TOKEN=x\n").unwrap();
    git(&r.dir, &["add", ".env"]);
    for (tool, input) in [
        ("terminal", json!({"cmd": "git commit -m x"})),
        (
            "exec_command",
            json!({"command": ["git", "commit", "-m", "x"]}),
        ),
        ("bash", json!({"metadata": {"command": "git commit -m x"}})),
    ] {
        let req = ApprovalRequest {
            tool_name: tool.into(),
            request_id: "1".into(),
            input,
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        assert!(matches!(
            check_request(Some(&r.dir), &req),
            Err(Blocked::SecretStaged(1))
        ));
        let ApprovalDecision::Deny { reason } = steer(ApprovalDecision::deny("declined"), &req)
        else {
            panic!("expected refusal");
        };
        assert!(reason.contains("tamma_git_commit"));
    }
}

#[test]
fn a_refusal_names_the_checked_tools() {
    for cmd in ["git commit -m x", "git push", "git -C app commit -m x"] {
        let ApprovalDecision::Deny { reason } = steer(ApprovalDecision::deny("no"), &bash(cmd))
        else {
            panic!("expected refusal");
        };
        assert!(reason.starts_with("no. "));
        assert!(reason.contains("tamma_git_commit"));
        assert!(reason.contains("tamma_git_push"));
    }
    assert!(matches!(
        steer(ApprovalDecision::deny("no"), &bash("ls")),
        ApprovalDecision::Deny { reason } if reason == "no"
    ));
    assert!(steer(ApprovalDecision::AllowOnce, &bash("git commit -m x")).is_allow());
    for b in [
        Blocked::SecretStaged(2),
        Blocked::SecretPushed(1),
        Blocked::Unreadable,
        Blocked::CheckFailed,
    ] {
        let m = b.message();
        assert!(m.contains("tamma_git_commit") && m.contains("tamma_git_push"));
        assert!(!m.contains('/'), "the refusal should contain no paths");
    }
}

#[test]
fn a_request_cwd_outside_the_turn_folder_fails_closed() {
    let r = repo();
    let mut req = bash("git commit -m x");
    req.input["cwd"] = json!("../elsewhere");
    assert!(matches!(
        check_request(Some(&r.dir), &req),
        Err(Blocked::Unreadable)
    ));
    std::fs::write(r.dir.join(".env"), "TOKEN=x\n").unwrap();
    git(&r.dir, &["add", ".env"]);
    assert!(matches!(
        check_request(Some(&r.dir), &bash("git commit -m x")),
        Err(Blocked::SecretStaged(1))
    ));
}

/// The environment a desktop app starts with on this platform by default (Finder or launchd,
/// a Linux desktop session, Explorer or the Start menu), with no `GIT_…` variable.
fn default_desktop_env(home: &str) -> Vec<(&'static str, String)> {
    let path = std::env::var("PATH").unwrap();
    let mut env = vec![("PATH", path)];
    if cfg!(windows) {
        env.extend([
            ("USERPROFILE", home.to_owned()),
            ("APPDATA", format!(r"{home}\AppData\Roaming")),
            ("LOCALAPPDATA", format!(r"{home}\AppData\Local")),
            ("TEMP", format!(r"{home}\AppData\Local\Temp")),
            ("TMP", format!(r"{home}\AppData\Local\Temp")),
            ("SystemRoot", r"C:\Windows".to_owned()),
            ("windir", r"C:\Windows".to_owned()),
            ("SystemDrive", "C:".to_owned()),
            ("ComSpec", r"C:\Windows\system32\cmd.exe".to_owned()),
            ("PATHEXT", ".COM;.EXE;.BAT;.CMD".to_owned()),
            ("ProgramFiles", r"C:\Program Files".to_owned()),
            ("ProgramData", r"C:\ProgramData".to_owned()),
            ("USERNAME", "dev".to_owned()),
            ("HOMEDRIVE", "C:".to_owned()),
            ("HOMEPATH", r"\Users\dev".to_owned()),
            ("OS", "Windows_NT".to_owned()),
            ("PROCESSOR_ARCHITECTURE", "AMD64".to_owned()),
            ("NUMBER_OF_PROCESSORS", "8".to_owned()),
        ]);
    } else if cfg!(target_os = "macos") {
        env.extend([
            ("HOME", home.to_owned()),
            ("USER", "dev".to_owned()),
            ("LOGNAME", "dev".to_owned()),
            ("SHELL", "/bin/zsh".to_owned()),
            ("TMPDIR", "/var/folders/xx/T/".to_owned()),
            ("SSH_AUTH_SOCK", "/private/tmp/launchd/Listeners".to_owned()),
            ("__CF_USER_TEXT_ENCODING", "0x1F5:0x0:0x0".to_owned()),
            ("XPC_SERVICE_NAME", "0".to_owned()),
            ("XPC_FLAGS", "0x0".to_owned()),
        ]);
    } else {
        env.extend([
            ("HOME", home.to_owned()),
            ("USER", "dev".to_owned()),
            ("LOGNAME", "dev".to_owned()),
            ("SHELL", "/bin/bash".to_owned()),
            ("LANG", "en_US.UTF-8".to_owned()),
            ("DISPLAY", ":0".to_owned()),
            ("XDG_RUNTIME_DIR", "/run/user/1000".to_owned()),
            ("XDG_SESSION_TYPE", "wayland".to_owned()),
            (
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/run/user/1000/bus".to_owned(),
            ),
        ]);
    }
    env
}

/// The environment a turn records for its approval checks, built as the hub builds it: the
/// agent's `LaunchEnv` from `desktop`, with `desktop` as this process's own environment.
fn turn_env(desktop: &[(&str, String)]) -> InheritedEnv {
    use tamma_providers::driver::{NullSink, TurnExecutionContext};
    use tamma_providers::ids::ProviderInstanceId;
    use tamma_providers::launch_env::LaunchEnv;
    use tamma_providers::profiles::ProfileLayout;
    use tamma_providers::registry::{InstanceSpec, Registry};
    let tmp = tempfile::tempdir().unwrap();
    let layout = ProfileLayout::new(tmp.path().to_path_buf()).unwrap();
    let mut reg = Registry::default();
    let inst = reg
        .create(
            InstanceSpec {
                instance_id: "claude-work".into(),
                driver: "claude".into(),
                ..InstanceSpec::default()
            },
            1,
        )
        .unwrap()
        .clone();
    let id = ProviderInstanceId::parse("claude-work").unwrap();
    let profile = layout.ensure(&id, &inst.driver).unwrap();
    let ambient: Vec<(String, String)> = desktop
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect();
    let launch = LaunchEnv::build(&inst, &profile, &ambient, None);
    let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let exec = TurnExecutionContext::new(std::sync::Arc::new(NullSink))
        .with_inherited_env_slot(slot.clone());
    {
        let as_os: Vec<(&str, &str)> = desktop.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let _desktop = tamma_decide::matrix::host_disk::hermetic_env(&as_os);
        exec.record_inherited_env(launch.vars().iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
    let env = slot.lock().unwrap().clone().unwrap();
    env
}

/// Tamma's own launch environment never blocks an ordinary commit or push: the launcher passes
/// no `GIT_…` variable through and sets only `GIT_PAGER`, and a desktop started the default way
/// on this platform has none. The variables a developer's terminal or Git Bash commonly adds
/// don't block either. A `GIT_DIR` in the desktop's own environment does.
#[test]
fn the_default_turn_environment_allows_an_ordinary_commit_and_push() {
    let r = repo();
    let home = r.dir.parent().unwrap().to_str().unwrap().to_owned();
    std::fs::write(r.dir.join("app.js"), "2\n").unwrap();
    git(&r.dir, &["add", "app.js"]);
    let defaults = default_desktop_env(&home);
    let mut terminal = defaults.clone();
    terminal.extend([
        ("GIT_EDITOR", "vim".to_owned()),
        ("GIT_ASKPASS", "/usr/libexec/askpass".to_owned()),
        ("GIT_SSH_COMMAND", "ssh -o BatchMode=yes".to_owned()),
        ("GIT_TERMINAL_PROMPT", "0".to_owned()),
        ("GIT_OPTIONAL_LOCKS", "0".to_owned()),
        // Git for Windows' wrapper (Git Bash) sets these, and no `GIT_…` name.
        ("MSYSTEM", "MINGW64".to_owned()),
        ("PLINK_PROTOCOL", "ssh".to_owned()),
    ]);
    for desktop in [&defaults, &terminal] {
        let env = turn_env(desktop);
        assert!(env.may_be_set("GIT_PAGER"), "the launcher's own pager");
        let commit = bash("git commit -m x");
        assert!(guard_check_request(Some(&r.dir), &commit, &env).is_ok());
        assert!(guard_check("git push origin feature", Some(&r.dir), &env).is_ok());
        assert!(!tamma_providers::shell_git_guard::commits_or_pushes(
            &bash("git status"),
            &env
        ));
    }
    git(&r.dir, &["commit", "-qm", "app"]);
    assert!(guard_check(
        "git push origin feature",
        Some(&r.dir),
        &turn_env(&defaults)
    )
    .is_ok());
    let mut redirected = defaults.clone();
    redirected.push(("GIT_DIR", r.remote.to_str().unwrap().to_owned()));
    assert!(matches!(
        guard_check(
            "git push origin feature",
            Some(&r.dir),
            &turn_env(&redirected)
        ),
        Err(Blocked::Unreadable)
    ));
}

/// Output-only and transport-only `GIT_…` names (a shepherd ruling) in the agent's environment
/// don't block an ordinary commit or push; transport security, client identity and near
/// misses of those names still do.
#[test]
fn trace_and_ca_variables_do_not_block_but_their_near_misses_do() {
    let r = repo();
    std::fs::write(r.dir.join("app.js"), "2\n").unwrap();
    git(&r.dir, &["add", "app.js"]);
    for name in [
        "GIT_TRACE",
        "GIT_TRACE_PACKET",
        "GIT_TRACE_SETUP",
        "GIT_TRACE_PERFORMANCE",
        "GIT_TRACE_CURL",
        "GIT_TRACE2",
        "GIT_TRACE2_EVENT",
        "GIT_TRACE2_PERF",
        "GIT_CURL_VERBOSE",
        "GIT_SSL_CAINFO",
        "GIT_SSL_CAPATH",
        "GIT_LFS_SKIP_SMUDGE",
        "GIT_LFS_SKIP_PUSH",
        "GIT_LFS_PROGRESS",
        "GIT_LFS_FORCE_PROGRESS",
    ] {
        let env = InheritedEnv::from_vars([(name, "1")]);
        assert!(
            guard_check("git commit -m x", Some(&r.dir), &env).is_ok(),
            "{name}"
        );
        assert!(
            guard_check("git push origin feature", Some(&r.dir), &env).is_ok(),
            "{name}"
        );
    }
    for name in [
        "GIT_SSL_NO_VERIFY",
        "GIT_SSL_CERT",
        "GIT_SSL_KEY",
        "GIT_TRACEX_DIR",
        "GIT_TRACE2X",
        "GIT_LFS",
        "GIT_LFS_X",
    ] {
        let env = InheritedEnv::from_vars([(name, "1")]);
        for command in ["git commit -m x", "git push origin feature"] {
            assert!(
                matches!(
                    guard_check(command, Some(&r.dir), &env),
                    Err(Blocked::Unreadable)
                ),
                "{name}: {command}"
            );
        }
    }
}
