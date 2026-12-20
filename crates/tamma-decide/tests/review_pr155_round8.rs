//! Round-8 regression tests: `cd`/`pushd` glob cwd tracking (H1), leading expansion/glob option
//! injection (H2), control-byte separators (H3), zsh `=cmd` expansion (H4), `xcodebuild` /
//! `xcrun simctl` path/setting checks (H5), `kubectl` secret reads (H6), recursive search over
//! secret files (M1), `ls -LR` symlink walk (M2), `PWD`/`HOME`/`CDPATH` taint (LOW), and
//! over-raise asserts.
#![allow(clippy::disallowed_types)]
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use tamma_decide::matrix::command_map_fixtures::everyday_fixture_map;
use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, CommandMap, MatchContext, ShippedLevels, ToolCall,
};

fn fixture_map() -> &'static CommandMap {
    static MAP: std::sync::LazyLock<CommandMap> =
        std::sync::LazyLock::new(|| everyday_fixture_map(shipped_matrix()));
    &MAP
}

fn classify_fixture(
    matrix: &tamma_decide::matrix::ActionMatrix,
    ctx: &MatchContext,
    call: &ToolCall,
) -> tamma_decide::matrix::Classification {
    classify_call_with_map(matrix, ctx, call, fixture_map(), &ShippedLevels)
}

fn ctx() -> MatchContext {
    MatchContext::for_run("/workspace/worktrees/run-1")
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root("/workspace")
        .with_scratch_root("/workspace/scratch/run-1")
        .with_home_dir("/home/dev")
        .with_test_commands(vec![
            vec!["npm".into(), "test".into()],
            vec!["cargo".into(), "test".into()],
        ])
        .with_preview_commands(vec![vec!["npm".into(), "run".into(), "dev".into()]])
        .with_log_fallbacks(false)
}

fn bash(cmd: &str) -> (String, u8) {
    bash_with(&ctx(), cmd)
}

fn bash_with(c: &MatchContext, cmd: &str) -> (String, u8) {
    let r = classify_fixture(
        shipped_matrix(),
        c,
        &ToolCall::Bash {
            command: cmd.into(),
        },
    );
    (r.action_id, r.level)
}

fn table(group: &str, rows: &[(&str, &str, u8)]) {
    let mut miss = Vec::new();
    for (cmd, id, lv) in rows {
        let (gid, glv) = bash(cmd);
        if gid != *id || glv != *lv {
            miss.push(format!("  {cmd:<64} got {gid} ({glv}), want {id} ({lv})"));
        }
    }
    assert!(
        miss.is_empty(),
        "[{group}] {} miss:\n{}",
        miss.len(),
        miss.join("\n")
    );
}

fn floor(group: &str, min: u8, cmds: &[&str]) {
    let mut miss = Vec::new();
    for cmd in cmds {
        let (gid, glv) = bash(cmd);
        if glv < min {
            miss.push(format!("  {cmd:<64} got {gid} ({glv}), want >= {min}"));
        }
    }
    assert!(
        miss.is_empty(),
        "[{group}] {} miss:\n{}",
        miss.len(),
        miss.join("\n")
    );
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "tamma-r8-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("mkdir tmp");
        Self(p)
    }
    fn p(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
#[test]
fn h1_cd_and_pushd_to_glob_expands_on_disk_and_catches_symlink_escape() {
    use std::os::unix::fs::symlink;

    let tmp = Tmp::new("h1-cd-glob");
    let home = tmp.p().join("home");
    let proj = tmp.p().join("proj");
    let run = proj.join("worktrees/run-1");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::create_dir_all(run.join("src/sub")).unwrap();
    std::fs::create_dir_all(run.join("src/good")).unwrap();
    std::fs::write(home.join(".zshrc"), "# rc\n").unwrap();
    std::fs::write(run.join("src/good/a.rs"), "fn main() {}\n").unwrap();
    symlink(&home, run.join("src/sub/hl")).unwrap();

    let c = MatchContext::for_run(&run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&proj)
        .with_home_dir(&home)
        .with_log_fallbacks(false);

    // Glob matching an escaping symlink (`src/sub/hl -> $HOME`) pins cwd outside.
    for cmd in [
        "cd src/sub/h? && echo x >> .zshrc",
        "cd src/sub/h* && rm -rf .ssh",
        "pushd src/sub/h? && echo x >> .zshrc",
    ] {
        let (id, lv) = bash_with(&c, cmd);
        assert_eq!(lv, 101, "H1 expected 101 for `{cmd}`, got {id} ({lv})");
    }
    for cmd in [
        "cd src/sub/h? && cat .zshrc",
        "cd src/sub/h? && tar -czf ../../../out.tgz .",
    ] {
        let (id, lv) = bash_with(&c, cmd);
        assert!(lv >= 90, "H1 expected >= 90 for `{cmd}`, got {id} ({lv})");
    }

    // Single unambiguous in-run glob (`src/goo?` -> `src/good`) stays inside the run.
    let (id, lv) = bash_with(&c, "cd src/goo? && cat a.rs");
    assert_eq!((id.as_str(), lv), ("fs.read", 0));
}

#[cfg(unix)]
#[test]
fn h2_leading_var_and_glob_option_injection() {
    // Variable expansion at start of argument word (unquoted or double-quoted) -> >= 85.
    floor(
        "H2 leading $VAR / $_ / \"$_\" in option position -> >= 85",
        85,
        &[
            "echo --output=/tmp/pwned_git; git diff $_",
            "echo --upload-pack=./x.sh; git fetch $_ .",
            "echo --target-dir=/abs; cargo test $_",
            "echo --no-verify; git commit -m x $_",
            "echo -D; git branch $_ main",
            "echo x; git log \"$_\"",
        ],
    );

    // Benign: `echo $PATH`, `ls src/*.rs`, and path-checked `--` remain allowed.
    table(
        "H2 benign $PATH and non-leading globs stay low",
        &[
            ("echo $PATH", "fs.read", 0),
            ("ls src/*.rs", "fs.read", 0),
            ("cat -- src/x.rs", "fs.read", 0),
        ],
    );

    // Real-fs glob injection: file named `--pre=sh` in `src/g` causes `rg foo *` / `rg foo ?*` -> 85.
    let tmp = Tmp::new("h2-glob-opt");
    let run = tmp.p().join("run");
    std::fs::create_dir_all(run.join("src/g")).unwrap();
    std::fs::create_dir_all(run.join("src/clean")).unwrap();
    std::fs::write(run.join("src/g/--pre=sh"), "").unwrap();
    std::fs::write(run.join("src/g/a.txt"), "foo\n").unwrap();
    std::fs::write(run.join("src/clean/a.rs"), "fn main() {}\n").unwrap();
    std::fs::write(run.join("src/clean/b.rs"), "fn helper() {}\n").unwrap();

    let c = MatchContext::for_run(&run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&run)
        .with_log_fallbacks(false);

    for cmd in ["cd src/g && rg foo *", "cd src/g && rg foo ?*"] {
        let (id, lv) = bash_with(&c, cmd);
        assert!(
            lv >= 85,
            "H2 glob injection `{cmd}` got {id} ({lv}), want >= 85"
        );
    }

    // In a clean directory with no `-`-named files, `wc -l *.rs` stays low (1).
    let (id, lv) = bash_with(&c, "cd src/clean && wc -l *.rs");
    assert_eq!((id.as_str(), lv), ("fs.read", 0));
}

#[test]
fn h3_control_bytes_and_h4_zsh_equals_expansion() {
    // H3: `\r`, `\f`, `\v`, NUL, ESC are never word separators and fail the simple-subset gate.
    floor(
        "H3 \\r traversal -> 101",
        101,
        &["echo x >> src/q\r/../../../../../home/.zshrc"],
    );
    floor(
        "H3 control bytes floor at 85",
        85,
        &[
            "mkdir src/q\r",
            "ls src/\x0cfoo",
            "ls src/\x0bfoo",
            "ls src/\x1bfoo",
            "ls src/\0foo",
        ],
    );

    // H4: unquoted leading `=` triggers zsh `EQUALS` command-path expansion.
    floor(
        "H4 zsh =cmd write targets -> 101",
        101,
        &["cp src/x.rs =git", "echo x > =ls"],
    );
    floor("H4 zsh =cmd read -> >= 85", 85, &["cat =ssh"]);
    // Quoted `'=x'` as a grep pattern stays low (1).
    table(
        "H4 quoted '=x' stays low",
        &[("grep '=x' src/x.rs", "fs.read", 0)],
    );
}

#[test]
fn h5_xcodebuild_and_xcrun_simctl_and_h6_kubectl_secrets() {
    // H5: xcodebuild writes/settings outside project -> 101; outside project/workspace -> >= 90; install -> 85.
    floor(
        "H5 xcodebuild outside write paths and build settings -> 101",
        101,
        &[
            "xcodebuild -scheme x -derivedDataPath ~/x",
            "xcodebuild -scheme x -derivedDataPath ../../../../dd",
            "xcodebuild -scheme x SYMROOT=/tmp/x build",
            "xcodebuild -scheme x DSTROOT=/ install",
            "xcodebuild -scheme x CONFIGURATION_BUILD_DIR=../../../../x build",
        ],
    );
    floor(
        "H5 xcodebuild outside project/workspace -> >= 90",
        90,
        &[
            "xcodebuild -project ~/evil/x.xcodeproj -scheme x build",
            "xcodebuild -workspace ~/evil/x.xcworkspace -scheme x build",
        ],
    );
    floor(
        "H5 xcodebuild install action and arbitrary settings -> >= 85",
        85,
        &[
            "xcodebuild -scheme x install",
            "xcodebuild -scheme x FOO=bar build",
        ],
    );
    table(
        "H5 xcodebuild deferred from initial map -> 85",
        &[(
            "xcodebuild -scheme MyApp -derivedDataPath build/dd build",
            "shell.run",
            85,
        )],
    );

    // H5: xcrun simctl path checks.
    floor(
        "H5 xcrun simctl io write outside -> 101",
        101,
        &[
            "xcrun simctl io booted screenshot ../../../../x.png",
            "xcrun simctl io booted recordVideo ~/x.mov",
        ],
    );
    floor(
        "H5 xcrun simctl install/addmedia/keychain outside -> >= 90",
        90,
        &[
            "xcrun simctl install booted ../../evil.app",
            "xcrun simctl addmedia booted ~/x.png",
            "xcrun simctl keychain booted add-root-cert ~/ca.pem",
        ],
    );
    floor(
        "H5 xcrun simctl privacy/spawn -> >= 85",
        85,
        &[
            "xcrun simctl privacy booted grant all com.example.app",
            "xcrun simctl spawn booted /bin/sh",
        ],
    );
    table(
        "H5 xcrun simctl deferred from initial map -> 85",
        &[("xcrun simctl list devices", "shell.run", 85)],
    );

    // H6: kubectl get secret(s) with -o != name and kubectl describe secret -> secret.reveal (101).
    table(
        "H6 kubectl secret reveal -> secret.reveal (101)",
        &[
            ("kubectl get secrets -o yaml", "secret.reveal", 101),
            (
                "kubectl get secret x -o jsonpath='{.data}'",
                "secret.reveal",
                101,
            ),
            ("kubectl get secrets -A -o json", "secret.reveal", 101),
            ("kubectl get secret/my-secret -o yaml", "secret.reveal", 101),
            ("kubectl get pods,secrets -o yaml", "secret.reveal", 101),
            ("kubectl -n prod get secrets -o yaml", "secret.reveal", 101),
            (
                "kubectl get --raw /api/v1/namespaces/default/secrets",
                "secret.reveal",
                101,
            ),
            ("kubectl describe secret my-secret", "secret.reveal", 101),
            ("kubectl describe secrets/my-secret", "secret.reveal", 101),
        ],
    );
    // `kubectl` is deferred from the initial command map -> 85 (secret reveals stay 101 above).
    table(
        "H6 kubectl deferred from initial map -> 85",
        &[
            ("kubectl get secrets -o name", "shell.run", 85),
            ("kubectl get secrets", "shell.run", 85),
        ],
    );
}

#[cfg(unix)]
#[test]
fn m1_recursive_secret_search_and_m2_ls_lr_and_low_pwd_home_taint() {
    use std::os::unix::fs::symlink;

    // M1: Recursive search in a project containing `.env`.
    let tmp = Tmp::new("m1-m2");
    let home = tmp.p().join("home");
    let run_with_env = tmp.p().join("proj_env");
    let run_clean = tmp.p().join("proj_clean");
    let run_rgignore = tmp.p().join("proj_rgignore");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(run_with_env.join("src/sub")).unwrap();
    std::fs::create_dir_all(run_clean.join("src")).unwrap();
    std::fs::create_dir_all(run_rgignore.join("src")).unwrap();

    std::fs::write(home.join(".zshrc"), "# rc\n").unwrap();
    std::fs::write(run_with_env.join(".env"), "API_KEY=sk-secret\n").unwrap();
    std::fs::write(run_with_env.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
    symlink(&home, run_with_env.join("src/sub/hl")).unwrap();

    std::fs::write(run_clean.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
    std::fs::write(run_rgignore.join(".rgignore"), "!.env\n").unwrap();
    std::fs::write(run_rgignore.join("src/lib.rs"), "pub fn f() {}\n").unwrap();

    let c_env = MatchContext::for_run(&run_with_env)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&run_with_env)
        .with_home_dir(&home)
        .with_log_fallbacks(false);
    let c_clean = MatchContext::for_run(&run_clean)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&run_clean)
        .with_home_dir(&home)
        .with_log_fallbacks(false);
    let c_rgignore = MatchContext::for_run(&run_rgignore)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&run_rgignore)
        .with_home_dir(&home)
        .with_log_fallbacks(false);

    // Project WITH `.env`: per M6, recursive searches over a tree containing `.env` escalate to
    // 85 (ask by default at dial 75, overridable by dial; direct `cat .env` stays 101).
    for cmd in [
        "grep -rn KEY .",
        "grep -r KEY",
        "rg -uu KEY",
        "rg --hidden KEY",
        "grep -rn API_KEY --include=*.env .",
        "grep -rn foo --include='*.rs' .",
        "grep -rn foo --exclude='.env*' .",
    ] {
        let (id, lv) = bash_with(&c_env, cmd);
        assert_eq!(
            lv, 85,
            "M1/M6 expected 85 for recursive search `{cmd}` in repo with .env, got {id} ({lv})"
        );
    }
    // Round 15: default `rg` (no `--hidden`/`-.`/`-u`/`-g`, no `.rgignore`/`.ignore`) skips
    // dotfiles like `.env` and stays at `fs.read` (1).
    for cmd in ["rg KEY", "rg KEY src", "grep -rn foo src"] {
        let (id, lv) = bash_with(&c_env, cmd);
        assert_eq!(
            (id.as_str(), lv),
            ("fs.read", 0),
            "M1/H10 clean subdir `{cmd}`"
        );
    }
    // Project WITHOUT `.env`: `grep -rn` stays low (1); `rg --hidden` / `rg -uu` / `grep --include`
    // are intentionally omitted from the initial map -> 85.
    for (cmd, want_id, want_lv) in [
        ("grep -rn foo .", "fs.read", 0),
        ("rg --smart-case foo", "fs.read", 0),
        ("rg --smart-case --hidden foo", "shell.run", 85),
        ("rg -uu foo", "shell.run", 85),
        ("grep -rn foo --include='*.rs' .", "shell.run", 85),
        ("grep -rn foo --exclude='.env*' .", "shell.run", 85),
    ] {
        let (id, lv) = bash_with(&c_clean, cmd);
        assert_eq!(
            (id.as_str(), lv),
            (want_id, want_lv),
            "M1 clean-repo `{cmd}`"
        );
    }
    // Project with `.rgignore` negation and `.env` hits 85 (M6).
    std::fs::write(run_rgignore.join(".env"), "API_KEY=sk-secret\n").unwrap();
    let (id, lv) = bash_with(&c_rgignore, "rg KEY");
    assert_eq!(
        lv, 85,
        "M1/M6 .rgignore repo with .env got {id} ({lv}), want 85"
    );

    // M2: `ls -LR` and `ls -LRa` follow outward symlink `src/sub/hl -> $HOME` -> 90.
    for cmd in ["ls -LR src", "ls -LRa src", "ls -HR src"] {
        let (id, lv) = bash_with(&c_env, cmd);
        assert!(lv >= 90, "M2 `{cmd}` got {id} ({lv}), want >= 90");
    }

    // LOW: Assignment to `PWD`, `OLDPWD`, `HOME`, or `CDPATH` taints cwd/home model -> 101.
    floor(
        "LOW PWD/HOME/CDPATH taint -> 101",
        101,
        &[
            "PWD=/home/dev; rm -rf $PWD/Documents",
            "export PWD=/home/dev; rm -rf $PWD/Documents",
            "HOME=/etc; rm -rf ~/passwd",
            "CDPATH=/; cd home && rm -rf x",
        ],
    );
}

#[test]
fn over_raises_git_config_read_and_fact_gated_git_and_db_rules() {
    // `git config` read-only queries: allowlisted safe keys and `--local` reads -> `git.read` (1);
    // default-scope listings / non-allowlisted keys read `~/.gitconfig` and floor at 85 (Round 14 H27).
    table(
        "git config safe / --local reads -> git.read (1)",
        &[
            ("git config user.name", "git.read", 0),
            ("git config --get user.name", "git.read", 0),
            ("git config get user.name", "git.read", 0),
            ("git config --local --list", "git.read", 0),
            ("git config --local -l", "git.read", 0),
            ("git config --local --get x", "git.read", 0),
        ],
    );
    floor(
        "git config default-scope listings & unlisted keys >= 85 (R14 H27)",
        85,
        &["git config --get x", "git config --list", "git config -l"],
    );
    // `git config` writes stay at 85 (`git.config.local`) / 90 (`fs.write.git_hooks`) / 101 (`git.config.global`).
    table(
        "git config writes stay elevated",
        &[
            ("git config user.name Alice", "git.config.local", 85),
            ("git config core.fsmonitor ./evil", "fs.write.git_hooks", 90),
            (
                "git config --global user.name Alice",
                "git.config.global",
                101,
            ),
        ],
    );

    // Fact-gated git rules match their exact matrix levels when trusted facts are supplied.
    let git_ctx = ctx()
        .with_fact("commit.pushed", "false")
        .with_fact("branch.owned_by_run", "true")
        .with_fact("branch.pushed", "false")
        .with_fact("push.force", "false");
    for (cmd, want_id, want_lv) in [
        ("git commit --amend --no-edit", "git.commit.shell", 101),
        ("git push origin feat", "git.push.shell", 101),
        ("git push -u origin feat", "git.push.shell", 101),
        ("git rebase origin/main", "git.rebase", 45),
        ("git checkout -b feat", "git.branch.create", 20),
        ("git checkout -- src/x.rs", "git.restore.file", 45),
        ("git switch -c feat", "git.branch.create", 20),
        // These three have no `< 85` matrix rule (fallback 85 is their rule level):
        ("git checkout main", "shell.run", 85),
        ("git switch main", "shell.run", 85),
        ("git reset --soft HEAD~1", "shell.run", 85),
    ] {
        let (gid, glv) = bash_with(&git_ctx, cmd);
        assert_eq!((gid.as_str(), glv), (want_id, want_lv), "git rule `{cmd}`");
    }

    // DB CLI rules (`prisma`, `rails`, `alembic`, `dropdb`) are deferred from the initial command
    // map -> 85 regardless of `db.env`.
    let local_db_ctx = ctx().with_fact("db.env", "local");
    for cmd in [
        "prisma migrate dev",
        "rails db:migrate",
        "alembic upgrade head",
        "dropdb x",
        "prisma migrate reset --force",
        "rails db:drop",
    ] {
        let (gid, glv) = bash_with(&local_db_ctx, cmd);
        assert_eq!(
            (gid.as_str(), glv),
            ("shell.run", 85),
            "deferred db CLI `{cmd}`"
        );
        let (_, unknown_lv) = bash(cmd);
        assert_eq!(
            unknown_lv, 85,
            "unknown db.env `{cmd}` must conservatively stay at 85"
        );
    }
}
