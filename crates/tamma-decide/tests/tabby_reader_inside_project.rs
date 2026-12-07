//! Benchmark run v0.1.48 Tabby (wf-01a24dc3-f97f-74da-8a2e-f0aee46f0544), item 3:
//! At 23:56:37 (research stage, seq 1000 `DECISION.AUDIT.MADE` & seq 1005
//! `DECISION.APPROVAL.REQUESTED`), the agent ran a read-only research command:
//!   `cd . && git ls-files && cat package.json && wc -l $(git ls-files | grep -v -e '^node_modules')`
//! (stored redacted as `cd . && git ls-files && cat package.json && wc -l <arg>` with `shape.parts`
//! recording inner `git ls-files` (`git.read`, 1), inner `grep -v -e <positional>` (`fs.read`, 1,
//! `options: ["-e", "-v"]`), and outer `wc` (`fs.read.outside`, 90, `reason: "map.structural_disqualifier"`,
//! `options: ["-e", "-l", "-v"]`, `arg_kinds: ["option", "positional", "positional", "positional",
//! "positional", "option", "option", "positional"]`)).
//!
//! The person waited 24 s (23:56:37 -> 23:57:01) to approve an inside-project read.
//! Every path emitted by `git ls-files` (filtered by `grep -v -e ...`) is a tracked file inside
//! the project; counting lines of tracked project files with `wc -l` must not be classed as
//! `fs.read.outside` (90).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::Command;

use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, CommandMap, MatchContext, ShippedLevels, ToolCall,
};

fn git(dir: &Path, args: &[&str]) {
    let st = Command::new("git")
        .env_remove("GIT_WORK_TREE")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(st.success(), "git {args:?} failed");
}

fn tabby_repo() -> (tempfile::TempDir, MatchContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let home = root.join("home");
    let state = root.join("state");
    let repo = root.join("tabby");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(repo.join("public")).unwrap();
    std::fs::write(repo.join("package.json"), r#"{"name":"tabby"}"#).unwrap();
    std::fs::write(repo.join("src/money.js"), "export const x = 1;\n").unwrap();
    std::fs::write(repo.join("public/app.js"), "console.log(1);\n").unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    let ctx = MatchContext::for_run(&repo)
        .with_project_root(&repo)
        .with_home_dir(&home)
        .with_state_root(&state)
        .with_sandbox_verified(true)
        .with_log_fallbacks(false);
    (tmp, ctx)
}

#[test]
fn wc_over_git_ls_files_substitution_is_an_inside_project_read() {
    let (_tmp, ctx) = tabby_repo();
    let cmd = "cd . && git ls-files && cat package.json && wc -l $(git ls-files | grep -v -e '^node_modules')";
    let cls = classify_call_with_map(
        shipped_matrix(),
        &ctx,
        &ToolCall::Bash {
            command: cmd.to_owned(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    );
    assert_ne!(
        cls.action_id, "fs.read.outside",
        "reading tracked files from `git ls-files` inside the project must not be classed as fs.read.outside (level {}): {cls:?}",
        cls.level
    );
    assert!(
        cls.level <= 20,
        "inside-project read chain should stay at read-only level (<=20), got {} ({})",
        cls.action_id,
        cls.level
    );
}

// ---------------------------------------------------------------------------------------------
// What the reader may and may not take as a listing of tracked files.
// ---------------------------------------------------------------------------------------------

/// `(action, level)` of `cmd` in the repository `ctx` is for.
fn classify(ctx: &MatchContext, cmd: &str) -> (String, u8) {
    let cls = classify_call_with_map(
        shipped_matrix(),
        ctx,
        &ToolCall::Bash {
            command: cmd.to_owned(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    );
    (cls.action_id, cls.level)
}

/// An inside read: the listing was known and every name is in the project.
fn assert_inside(ctx: &MatchContext, cmd: &str) {
    let (action, level) = classify(ctx, cmd);
    assert!(level <= 20, "{cmd}: an inside read, got {action} {level}");
}

/// The listing was not taken as known: the command asks as a read Tamma cannot place (or
/// higher).
fn assert_not_inside(ctx: &MatchContext, cmd: &str) {
    let (action, level) = classify(ctx, cmd);
    assert!(
        level >= 90,
        "{cmd}: must not read as inside, got {action} {level}"
    );
}

/// The tabby repository with `setup` run in it before its first commit.
fn repo_with(setup: impl FnOnce(&Path)) -> (tempfile::TempDir, MatchContext, std::path::PathBuf) {
    let (tmp, _) = tabby_repo();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let repo = root.join("tabby");
    setup(&repo);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "setup"]);
    let ctx = MatchContext::for_run(&repo)
        .with_project_root(&repo)
        .with_home_dir(root.join("home"))
        .with_state_root(root.join("state"))
        .with_sandbox_verified(true)
        .with_log_fallbacks(false);
    (tmp, ctx, repo)
}

/// Filters that only drop or reorder lines keep the listing, from the top or a subfolder.
#[test]
fn line_filters_and_a_subfolder_keep_the_listing() {
    let (_tmp, ctx) = tabby_repo();
    for cmd in [
        "wc -l $(git ls-files)",
        "wc -l $(git ls-files | sort)",
        "wc -l $(git ls-files | sort -u | head -n 2)",
        "wc -l $(git ls-files | grep -E 'js$')",
        "wc -l $(git ls-files | grep -v node_modules | tail -1)",
        "wc -l $(git ls-files | grep --invert-match --regexp=x | uniq)",
        "cd src && wc -l $(git ls-files)",
        "cd . && git status && wc -l $(git ls-files)",
    ] {
        assert_inside(&ctx, cmd);
    }
}

/// A `git` that may read another repository, index or work tree, or list more than tracked
/// files, and any command that is not `git ls-files` or a line filter, gives a value not
/// known here.
#[test]
fn another_git_or_another_filter_is_not_a_listing() {
    let (_tmp, ctx) = tabby_repo();
    for cmd in [
        "wc -l $(git -C /tmp ls-files)",
        "wc -l $(git --git-dir=.git ls-files)",
        "wc -l $(git --work-tree=/ ls-files)",
        "wc -l $(git -c core.worktree=/ ls-files)",
        "wc -l $(git ls-files --others)",
        "wc -l $(git ls-files -o)",
        "wc -l $(git ls-files -u)",
        "wc -l $(git ls-files --full-name)",
        "wc -l $(git ls-files -z)",
        "wc -l $(git ls-files /etc)",
        "wc -l $(GIT_DIR=/x git ls-files)",
        "wc -l $(command git ls-files)",
        "wc -l $(/usr/bin/git ls-files)",
        "wc -l $(echo /etc/passwd)",
        "wc -l $(git ls-files; echo /etc/passwd)",
        "wc -l $(git ls-files && echo /etc/passwd)",
        "wc -l $(git ls-files | sed 's,^,/etc/,')",
        "wc -l $(git ls-files | awk '{print \"/\" $0}')",
        "wc -l $(git ls-files | tr a /)",
        "wc -l $(git ls-files | xargs echo)",
        "wc -l $(git ls-files | grep -H x)",
        "wc -l $(git ls-files | grep -n x)",
        "wc -l $(git ls-files | grep -o x)",
        "wc -l $(git ls-files | grep -f /etc/hosts)",
        "wc -l $(git ls-files | grep x /etc/hosts)",
        "wc -l $(git ls-files | grep -e x /etc/hosts)",
        "wc -l $(git ls-files | grep)",
        "wc -l $(git ls-files | sort -o /tmp/x)",
        "wc -l $(git ls-files | sort /etc/hosts)",
        "wc -l $(git ls-files | head -c 5)",
        "wc -l $(git ls-files | head /etc/hosts)",
        "wc -l $(git ls-files | tail -f)",
        "wc -l $(git ls-files | uniq -c)",
        "wc -l $(git ls-files | grep $p)",
        "wc -l $(git ls-files 2>/etc/x)",
    ] {
        assert_not_inside(&ctx, cmd);
    }
}

/// Once the script may have changed what git reads (a `GIT_…` variable, a `git` that writes,
/// a word naming `.git`) or the folder is not the checkout, the listing is not known.
#[test]
fn a_script_that_may_change_what_git_reads_has_no_listing() {
    let (_tmp, ctx) = tabby_repo();
    for cmd in [
        "export GIT_WORK_TREE=/; wc -l $(git ls-files)",
        "GIT_INDEX_FILE=/tmp/i; wc -l $(git ls-files)",
        "git config core.worktree / && wc -l $(git ls-files)",
        "git add -A && wc -l $(git ls-files)",
        "git -C . status && wc -l $(git ls-files)",
        "cp /tmp/x .git/index && wc -l $(git ls-files)",
        "cd /tmp && wc -l $(git ls-files)",
        "cd $d && wc -l $(git ls-files)",
        "read $n; wc -l $(git ls-files)",
    ] {
        assert_not_inside(&ctx, cmd);
    }
    // The same commands without the change read inside.
    assert_inside(&ctx, "git status && wc -l $(git ls-files)");
    // A name set with its letters quoted apart is still a `GIT_…` variable, and a part that
    // may set any name (a name read from a variable, a setter under a wrapper) may set one,
    // even when a later `cd` names the checkout again.
    let (_tmp, ctx, repo) = repo_with(|_| {});
    let back = format!("cd {} && wc -l $(git ls-files)", repo.display());
    assert_inside(&ctx, &back);
    assert_inside(&ctx, &format!("true; {back}"));
    for before in [
        "export GI''T_DIR=/x",
        "export G\\IT_DIR=/x",
        "export \"GIT\"_DIR=/x",
        "read -r G''IT_DIR",
        "read $n",
        "export $n=/x",
        "time read -r f",
        "printf -v x hi",
    ] {
        assert_not_inside(&ctx, &format!("{before}; {back}"));
    }
}

/// What a case does to the repository before its commit.
type Setup = Box<dyn FnOnce(&Path)>;

/// A tracked name a program may read as an option or the shell may split or expand, a
/// tracked link, a submodule, or a file now replaced by a link: the listing is not given.
#[cfg(unix)]
#[test]
fn a_tracked_path_that_could_escape_or_trick_the_command_has_no_listing() {
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("money.js"), "secret\n").unwrap();
    let outside_dir = outside.path().to_path_buf();
    let cases: Vec<(&str, Setup)> = vec![
        (
            "a tracked link to a file outside",
            Box::new(|r: &Path| std::os::unix::fs::symlink("/etc/hosts", r.join("hosts")).unwrap()),
        ),
        (
            "a name that is an option",
            Box::new(|r: &Path| std::fs::write(r.join("--files0-from=x"), "").unwrap()),
        ),
        (
            "a short option",
            Box::new(|r: &Path| std::fs::write(r.join("-f"), "").unwrap()),
        ),
        (
            "a name with a space",
            Box::new(|r: &Path| std::fs::write(r.join("a b.js"), "").unwrap()),
        ),
        (
            "a name with a glob",
            Box::new(|r: &Path| std::fs::write(r.join("a*.js"), "").unwrap()),
        ),
        (
            "a name with a control character",
            Box::new(|r: &Path| std::fs::write(r.join("a\u{1}.js"), "").unwrap()),
        ),
    ];
    for (what, setup) in cases {
        let (_tmp, ctx, _) = repo_with(setup);
        let (action, level) = classify(&ctx, "wc -l $(git ls-files)");
        assert!(
            level >= 90,
            "{what}: must not read as inside, got {action} {level}"
        );
    }
    // A submodule's gitlink.
    let (_tmp, ctx, repo) = repo_with(|_| {});
    let head = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&repo)
        .output()
        .unwrap();
    let head = String::from_utf8(head.stdout).unwrap();
    let info = format!("160000,{},sub", head.trim());
    git(&repo, &["update-index", "--add", "--cacheinfo", &info]);
    assert_not_inside(&ctx, "wc -l $(git ls-files)");
    // A tracked file replaced by a link to one outside, and a tracked folder by a link to a
    // folder outside, after the commit (the index still says regular files).
    let (_tmp, ctx, repo) = repo_with(|_| {});
    std::fs::remove_file(repo.join("src/money.js")).unwrap();
    std::os::unix::fs::symlink(outside_dir.join("money.js"), repo.join("src/money.js")).unwrap();
    assert_not_inside(&ctx, "wc -l $(git ls-files)");
    let (_tmp, ctx, repo) = repo_with(|_| {});
    std::fs::remove_dir_all(repo.join("src")).unwrap();
    std::os::unix::fs::symlink(&outside_dir, repo.join("src")).unwrap();
    assert_not_inside(&ctx, "wc -l $(git ls-files)");
}

/// A repository whose config moves the work tree, or includes a file that may: no listing.
#[test]
fn a_config_that_may_move_the_work_tree_has_no_listing() {
    for (key, value) in [("core.worktree", "."), ("include.path", "other")] {
        let (_tmp, ctx, repo) = repo_with(|_| {});
        git(&repo, &["config", key, value]);
        assert_not_inside(&ctx, "wc -l $(git ls-files)");
    }
}

/// A `GIT_…` variable in the environment the agent's shell inherits may point git at another
/// repository: no listing. Run in a child process so the variable reaches no other test.
#[test]
fn an_inherited_git_variable_has_no_listing() {
    const NAME: &str = "an_inherited_git_variable_has_no_listing";
    let (_tmp, ctx) = tabby_repo();
    if std::env::var_os("GIT_WORK_TREE").is_some() {
        assert_not_inside(&ctx, "wc -l $(git ls-files)");
        return;
    }
    assert_inside(&ctx, "wc -l $(git ls-files)");
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--nocapture"])
        .env("GIT_WORK_TREE", "/")
        .status()
        .unwrap();
    assert!(
        status.success(),
        "the child with GIT_WORK_TREE set failed: {status:?}"
    );
}

/// A linked worktree (`.git` is a file naming its git folder) reads the same as a checkout.
#[test]
fn a_linked_worktree_reads_its_own_index() {
    let (tmp, _ctx, repo) = repo_with(|_| {});
    let linked = tamma_core::paths::canonicalize(tmp.path())
        .unwrap()
        .join("linked");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt",
            linked.to_str().unwrap(),
        ],
    );
    let ctx = MatchContext::for_run(&linked)
        .with_project_root(&linked)
        .with_sandbox_verified(true)
        .with_log_fallbacks(false);
    assert_inside(&ctx, "wc -l $(git ls-files | grep -v -e '^node_modules')");
}

/// A part before the listing that swaps a tracked file for a link outside is itself a write
/// outside (101): the listing reads it as the same names spelled out do.
#[test]
fn a_link_swapped_in_before_the_listing_asks_as_the_names_spelled_out_do() {
    let (_tmp, ctx) = tabby_repo();
    for (listed, spelled) in [
        (
            "ln -sf /etc/passwd src/money.js && wc -l $(git ls-files)",
            "ln -sf /etc/passwd src/money.js && wc -l package.json public/app.js src/money.js",
        ),
        (
            "rm src/money.js; ln -s /etc/passwd src/money.js; wc -l $(git ls-files)",
            "rm src/money.js; ln -s /etc/passwd src/money.js; wc -l src/money.js",
        ),
    ] {
        let got = classify(&ctx, listed);
        assert_eq!(got, classify(&ctx, spelled), "{listed}");
        assert_eq!(got, ("fs.write.outside".to_owned(), 101), "{listed}");
    }
}

