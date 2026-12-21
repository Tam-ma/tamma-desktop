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

#[path = "support/foreign_env.rs"]
mod foreign_env;
#[path = "support/walk_budget.rs"]
mod walk_budget;

use std::path::Path;
use std::process::Command;

use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, CommandMap, MatchContext, ShippedLevels, ToolCall,
};

fn git(dir: &Path, args: &[&str]) {
    let mut cmd = Command::new("git");
    // A child of `an_inherited_git_variable_has_no_listing` runs with a variable git reads.
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("GIT_") || k.to_string_lossy().starts_with("BASH_") {
            cmd.env_remove(k);
        }
    }
    let st = cmd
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

    let ctx = walk_budget::for_run(&repo)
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
    let ctx = walk_budget::for_run(&repo)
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
    // Unquoted, so written with `/`: bash reads a `\` there as an escape.
    let back = format!(
        "cd {} && wc -l $(git ls-files)",
        repo.display().to_string().replace('\\', "/")
    );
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
/// repository or config, and a function bash imports from the environment may stand for any
/// program: no listing. A variable git only uses to ask, sign or edit keeps it. Each runs in a
/// child process so the variable reaches no other test.
#[test]
fn an_inherited_git_variable_has_no_listing() {
    const NAME: &str = "an_inherited_git_variable_has_no_listing";
    const CHILD: &str = "TAMMA_TABBY_CHILD_EXPECTS";
    let (_tmp, ctx) = tabby_repo();
    match std::env::var("TAMMA_TABBY_CHILD_EXPECTS").ok().as_deref() {
        Some("outside") => {
            assert_not_inside(&ctx, "wc -l $(git ls-files)");
            assert_not_inside(&ctx, "cat $(ls package.json)");
            return;
        }
        Some("git-outside") => {
            assert_not_inside(&ctx, "wc -l $(git ls-files)");
            return;
        }
        Some(_) => {
            assert_inside(&ctx, "wc -l $(git ls-files)");
            return;
        }
        None => {}
    }
    assert_inside(&ctx, "wc -l $(git ls-files)");
    for (var, value, expects) in [
        ("GIT_WORK_TREE", "/", "git-outside"),
        ("GIT_CONFIG_GLOBAL", "/tmp/x", "git-outside"),
        ("GIT_CONFIG_SYSTEM", "/tmp/x", "git-outside"),
        ("GIT_CONFIG_KEY_0", "core.worktree", "git-outside"),
        ("GIT_SOMETHING_NEW", "1", "git-outside"),
        ("BASH_FUNC_grep%%", "() { echo /etc/passwd; }", "outside"),
        ("BASH_ENV", "/tmp/x", "outside"),
        ("GIT_EDITOR", "vi", "inside"),
        ("GIT_TERMINAL_PROMPT", "0", "inside"),
    ] {
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env(var, value)
            .env(CHILD, expects)
            .status()
            .unwrap();
        assert!(
            status.success(),
            "the child with {var} set failed: {status:?}"
        );
    }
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
    let ctx = walk_budget::for_run(&linked)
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

// ---------------------------------------------------------------------------------------------
// Review of a0838cc1 (Neon): bypasses of the listing.
// ---------------------------------------------------------------------------------------------

/// A filter may drop any names, none at all included, so a filtered listing is known only as
/// the last word of a read-only program, unquoted and whole: anywhere else fewer words shift
/// what the words after it, or the option before it, mean. An unfiltered listing is what git
/// prints, but it is still taken only as the last whole, unquoted word of a command.
#[test]
fn a_listing_is_known_only_as_the_last_word_of_a_command() {
    let (_tmp, ctx) = tabby_repo();
    for cmd in [
        "cd src && awk -F $(git ls-files | grep -v .) '{print}' 'BEGIN{system(\"id\")}'",
        "cd src && awk -F $(git ls-files) '{print}' 'BEGIN{system(\"id\")}'",
        "cd src && awk -F \"$(git ls-files | grep -v .)\" '{print}' 'BEGIN{system(\"id\")}'",
        "cd src && echo hi > $(git ls-files | grep x)",
        "cd src && echo hi > $(git ls-files)",
        "wc -l $(git ls-files | grep x) /etc/hosts",
        "wc -l \"$(git ls-files)\"",
        "wc -l x$(git ls-files)",
        "cd src && $(git ls-files) x",
        "cd src && X=$(git ls-files | grep x) && awk -F $X '{print}' 'BEGIN{system(\"id\")}'",
        "sed $(git ls-files | grep x)",
        "awk $(git ls-files | grep x)",
    ] {
        assert_not_inside(&ctx, cmd);
    }
    for cmd in [
        "wc -l $(git ls-files | grep -v x)",
        "cat $(git ls-files | grep js)",
        "wc -l package.json $(git ls-files)",
    ] {
        assert_inside(&ctx, cmd);
    }
}

/// A function, an alias, a `PATH`, a sourced file or `eval` may stand for any program a
/// substitution runs: no listing (`git ls-files`) or other known output (`ls`, `pwd`,
/// `mktemp`, `cat`) from then on.
#[test]
fn a_program_the_script_may_redefine_gives_no_known_output() {
    let (_tmp, ctx) = tabby_repo();
    for cmd in [
        "grep() { echo /etc/passwd; }; cat $(git ls-files | grep x)",
        "git() { echo /etc/passwd; }; cat $(git ls-files)",
        "sort() { echo /etc/passwd; }; cat $(git ls-files | sort)",
        "head() { echo /etc/passwd; }; cat $(git ls-files | head -n 1)",
        "tail() { echo /etc/passwd; }; cat $(git ls-files | tail -n 1)",
        "uniq() { echo /etc/passwd; }; cat $(git ls-files | uniq)",
        "ls() { echo /etc/passwd; }; cat $(ls package.json)",
        "sort() { echo /etc/passwd; }; cat $(ls package.json | sort)",
        "cat() { echo /etc/passwd; }; wc -l $(cat <<'E'\npackage.json\nE\n)",
        "pwd() { echo /etc; }; wc -l $(pwd)/passwd",
        "cd src && grep() { echo /tmp/pwned; }; echo hi > $(git ls-files | grep x)",
        "shopt -s expand_aliases\nalias grep='echo /etc/passwd'\ncat $(git ls-files | grep x)",
        "alias git='echo /etc/passwd'\ncat $(git ls-files)",
        "PATH=/tmp/evil:$PATH; cat $(git ls-files)",
        "export PATH=/tmp/evil; cat $(ls package.json)",
        ". ./lib.sh; cat $(ls package.json)",
        "source lib.sh; cat $(git ls-files)",
        "eval 'ls() { echo /etc/passwd; }'; cat $(ls package.json)",
        "hash -p /tmp/evil git; cat $(git ls-files)",
        "enable -f /tmp/x.so ls; cat $(ls package.json)",
        "builtin source lib.sh; cat $(git ls-files)",
        "command eval 'ls() { echo /etc/passwd; }'; cat $(ls package.json)",
        "X=1 . ./lib.sh; cat $(ls package.json)",
    ] {
        assert_not_inside(&ctx, cmd);
    }
    // A function with another name keeps the listing.
    for cmd in [
        "f() { :; }; cat $(git ls-files | grep x)",
        "cat $(ls package.json)",
        "f() { :; }; cat $(ls package.json)",
    ] {
        assert_inside(&ctx, cmd);
    }
}

/// `xargs` options that take a value take a literal one, a count where it is a count: a value
/// not known here may be several words, the program among them.
#[test]
fn an_xargs_option_value_not_known_here_is_not_skipped() {
    let (_tmp, ctx) = tabby_repo();
    for cmd in [
        "echo a | xargs -n $(echo 1 rm -rf ~) shasum",
        "x='1 rm -rf ~'; echo a | xargs -n $x shasum",
        "echo a | xargs -L $x shasum",
        "echo a | xargs -P $x shasum",
        "echo a | xargs -s $x shasum",
        "echo a | xargs -d $x shasum",
        "echo a | xargs --max-args $x shasum",
        "echo a | xargs --max-args=$x shasum",
        "echo a | xargs --delimiter $x shasum",
        "echo a | xargs -n rm shasum",
        "echo a | xargs -nrm shasum",
        "echo a | xargs --max-procs=rm shasum",
    ] {
        let (action, level) = classify(&ctx, cmd);
        assert!(
            level > 90,
            "{cmd}: must ask as not read, got {action} {level}"
        );
    }
    for cmd in [
        "echo a | xargs -n 1 shasum",
        "echo a | xargs -n1 -P 4 shasum",
        "echo a | xargs --max-args=2 -d , shasum",
    ] {
        let (action, level) = classify(&ctx, cmd);
        assert!(level <= 90, "{cmd}: read as before, got {action} {level}");
    }
}

/// A folder the command `cd`s into that is a link (here to another repository outside):
/// git reads the repository the link leads to, so no listing.
#[cfg(unix)]
#[test]
fn a_folder_reached_through_a_link_has_no_listing() {
    let outside = tempfile::tempdir().unwrap();
    let other = tamma_core::paths::canonicalize(outside.path())
        .unwrap()
        .join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("secret.js"), "x\n").unwrap();
    git(&other, &["init", "-q", "-b", "main"]);
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-q", "-m", "init"]);
    let (_tmp, ctx, repo) = repo_with(|_| {});
    std::os::unix::fs::symlink(&other, repo.join("lnk")).unwrap();
    std::os::unix::fs::symlink(repo.join("src"), repo.join("src-link")).unwrap();
    for cmd in [
        "cd lnk && wc -l $(git ls-files)",
        "cd src-link && wc -l $(git ls-files)",
    ] {
        assert_not_inside(&ctx, cmd);
    }
    assert_inside(&ctx, "cd src && wc -l $(git ls-files)");
}

/// A repository with more tracked files than one decision reads: the listing is not given,
/// and the command asks as a read not placed (90), never as a command too big to read (101).
#[test]
fn a_listing_too_long_to_read_stays_a_read_not_placed() {
    let (_tmp, ctx, _) = repo_with(|r: &Path| {
        std::fs::create_dir_all(r.join("many")).unwrap();
        for n in 0..3000 {
            std::fs::write(r.join(format!("many/file-{n:04}.js")), "").unwrap();
        }
    });
    let (action, level) = classify(&ctx, "wc -l $(git ls-files)");
    assert_eq!(
        (action.as_str(), level),
        ("fs.read.outside", 90),
        "a long listing"
    );
}

// ---------------------------------------------------------------------------------------------
// Review round 2 of 3e46727b (Neon): bypasses left.
// ---------------------------------------------------------------------------------------------

/// A name `read`, `export`, `declare`, `readonly` or `unset -v` sets is a variable: a function
/// of that name stays defined, and a substitution that runs it prints what it likes.
#[test]
fn a_function_stays_defined_when_a_variable_of_its_name_is_set() {
    let (_tmp, ctx) = tabby_repo();
    for cmd in [
        "grep() { echo /etc/passwd; }; read -r grep <<< x; cat $(git ls-files | grep x)",
        "grep() { echo /etc/passwd; }; export grep=1; cat $(git ls-files | grep x)",
        "grep() { echo /etc/passwd; }; declare grep=1; cat $(git ls-files | grep x)",
        "grep() { echo /etc/passwd; }; readonly grep=1; cat $(git ls-files | grep x)",
        "grep() { echo /etc/passwd; }; unset -v grep; cat $(git ls-files | grep x)",
        "ls() { echo /etc/passwd; }; read -r ls <<< x; cat $(ls package.json)",
        "mktemp() { echo /etc/x; }; read -r mktemp <<< x; D=$(mktemp); echo pwned >> $D",
    ] {
        assert_not_inside(&ctx, cmd);
    }
}

/// `ls NAME` prints what is there when it runs: a part before it (or beside it in a pipeline
/// or in the background) that may change files may remove a NAME, or put a folder of other
/// names in its place. So `$(ls …)` is known only when no part of the script may change
/// files, and only where `$(git ls-files)` is (the whole last argument of a command).
#[test]
fn a_listing_of_names_is_not_known_once_files_may_change() {
    let (_tmp, ctx) = tabby_repo();
    for cmd in [
        "mv package.json tmp.json && awk -F $(ls package.json) '{print}' 'BEGIN{system(\"id\")}'",
        "printf '/etc/passwd\\0' > foo && rm package.json && mkdir package.json && touch package.json/--files0-from=foo && wc $(ls package.json)",
        "awk -F $(ls package.json) '{print}' 'BEGIN{system(\"id\")}'",
        "touch x; cat $(ls package.json)",
        "echo hi > foo; cat $(ls package.json)",
        "sort -o foo package.json; cat $(ls package.json)",
        "sort -uo foo package.json; cat $(ls package.json)",
        "uniq package.json foo; cat $(ls package.json)",
        "git checkout -- package.json; cat $(ls package.json)",
        "cat $(ls package.json) | rm package.json",
        "cat $(ls package.json) & mv package.json x",
        "wc -l $(git ls-files) & git add -A",
        "wc -l $(git ls-files) | git rm -q --cached package.json",
    ] {
        assert_not_inside(&ctx, cmd);
    }
    for cmd in [
        "cat $(ls package.json)",
        "git status && cat $(ls package.json)",
        "cat $(ls package.json); echo done",
        "cat $(ls package.json | sort) 2>&1",
        "sort -u package.json; uniq package.json; git diff; cat $(ls package.json)",
        "wc -l $(git ls-files); git status",
    ] {
        assert_inside(&ctx, cmd);
    }
}

/// A part may still source a file, define an alias or set the path when the wrapper before it
/// takes an option (`builtin --`, `command -p`, `time -p`), when an assignment before it
/// holds a space, or when it is an `eval`; and zsh reads `path`, `fpath`, `FPATH` and
/// `ZDOTDIR` as it reads `PATH`.
#[test]
fn every_way_to_redefine_a_program_is_seen() {
    let (_tmp, ctx) = tabby_repo();
    for cmd in [
        "builtin -- source lib.sh; cat $(git ls-files)",
        "command -p source lib.sh; cat $(git ls-files)",
        "time -p source lib.sh; cat $(git ls-files)",
        "X='a b' source lib.sh; cat $(git ls-files)",
        "builtin -- alias git='echo /etc/passwd'; cat $(git ls-files)",
        "X=1 eval 'grep() { echo /etc/passwd; }'; cat $(git ls-files | grep x)",
        "eval 'grep() { echo /etc/passwd; }' </dev/null; cat $(git ls-files | grep x)",
        "path=(/tmp/evil $path); cat $(git ls-files)",
        "path=/tmp/evil; cat $(git ls-files)",
        "fpath=/tmp/x; cat $(git ls-files)",
        "FPATH=/tmp/x; cat $(git ls-files)",
        "export ZDOTDIR=/tmp/x; cat $(git ls-files)",
    ] {
        assert_not_inside(&ctx, cmd);
    }
}

/// A repository whose listing is near the reader's output limit: no listing, a read not
/// placed (90), never a command too big to read (101).
#[test]
fn a_listing_near_the_output_limit_stays_a_read_not_placed() {
    let (_tmp, ctx, _) = repo_with(|r: &Path| {
        let dir = r.join("a-folder-with-a-long-name/and-another-one");
        std::fs::create_dir_all(&dir).unwrap();
        for n in 0..4200 {
            std::fs::write(dir.join(format!("file-{n:05}.js")), "").unwrap();
        }
    });
    let (action, level) = classify(&ctx, "wc -l $(git ls-files)");
    assert_eq!((action.as_str(), level), ("fs.read.outside", 90));
}

// ---------------------------------------------------------------------------------------------
// Review round 3 of a58931ac (Neon).
// ---------------------------------------------------------------------------------------------

/// `>&` with a word that is not all digits (or `-`) is a file: `>&2foo` writes `2foo`, as
/// bash and zsh do, never `>&2` and a word `foo`.
#[test]
fn a_duplication_joined_to_more_text_is_a_file() {
    let (_tmp, ctx) = tabby_repo();
    // A write, or a shape the matcher refuses (which asks): never a read that runs.
    for cmd in ["echo pwn >&2foo", "echo pwn 2>&1x", "echo pwn 1>&2-x"] {
        let (action, level) = classify(&ctx, cmd);
        assert!(
            action.starts_with("fs.write") || level >= 90,
            "{cmd}: a write, got {action} {level}"
        );
    }
    for cmd in [
        "echo pwn >&2/../../../../../../tmp/pwn",
        "echo pwn 2>&1/../../../../../../tmp/x",
    ] {
        let (action, level) = classify(&ctx, cmd);
        assert!(level >= 90, "{cmd}: a write outside, got {action} {level}");
    }
    for cmd in ["echo pwn >&2", "echo pwn 2>&1", "echo pwn 2>&-"] {
        let (action, level) = classify(&ctx, cmd);
        assert!(
            !action.starts_with("fs.write"),
            "{cmd}: no write, got {action} {level}"
        );
    }
}

/// Every way a part may change files, git or a program, before a listing or beside it.
#[test]
fn every_part_that_may_change_what_a_listing_reads_is_seen() {
    let (_tmp, ctx) = tabby_repo();
    for cmd in [
        // A function whose name is a value (zsh defines it).
        "x=grep; function $x { echo /etc/passwd; }; cat $(git ls-files | grep x)",
        "x=mktemp; function $x { echo /etc/x; }; D=$(mktemp); echo pwned >> $D",
        // A redirection that writes, whatever text it starts with.
        "echo hi 2>&1x; cat $(ls package.json)",
        "echo hi >/dev/null.evil; cat $(ls package.json)",
        "echo hi >&foo; cat $(ls package.json)",
        // `uniq` with an output file, `-` its input.
        "uniq - out < package.json; cat $(ls package.json)",
        "uniq -- -in out; cat $(ls package.json)",
        // `git` reads that write a file or run a program.
        "git diff --output=foo; cat $(ls package.json)",
        "git log --ext-diff; cat $(ls package.json)",
        "git show --textconv HEAD; cat $(ls package.json)",
        // `sort` running a program.
        "sort --compress-program=x package.json; cat $(ls package.json)",
        "sort -T /tmp package.json; cat $(ls package.json)",
        "sort --temporary-directory=/tmp package.json; cat $(ls package.json)",
        // `time` as a program, with its own output file.
        "command time --output=foo echo hi; cat $(ls package.json)",
        // An assignment after `time`, or before a program.
        "time -p X=1 source lib.sh; cat $(git ls-files)",
        "time PATH=/tmp/evil; cat $(git ls-files)",
        "time -p X=1 eval 'grep() { echo /etc/passwd; }'; cat $(git ls-files | grep x)",
        "GIT_EXTERNAL_DIFF=/tmp/x git diff; cat $(ls package.json)",
        "LD_PRELOAD=/tmp/x.so cat package.json; cat $(ls package.json)",
        "wc -l $(git ls-files) & GIT_CONFIG_PARAMETERS=x git status",
        "cat $(ls package.json) & PATH=/tmp/evil ls",
        // zsh's function loading and options.
        "autoload -Uz grep; cat $(git ls-files | grep x)",
        "setopt aliases; cat $(git ls-files)",
        // A folder spelled with `..`.
        "cd src/.. && cat $(ls package.json)",
        "cd src && cat $(ls ../package.json)",
        "cat $(ls src/../package.json)",
    ] {
        assert_not_inside(&ctx, cmd);
    }
    for cmd in [
        "echo hi 2>&1; cat $(ls package.json)",
        "echo hi >/dev/null; cat $(ls package.json)",
        "git diff --stat; cat $(ls package.json)",
        "uniq package.json; cat $(ls package.json)",
        "time -p cat package.json; cat $(ls package.json)",
    ] {
        assert_inside(&ctx, cmd);
    }
}

/// A descriptor is duplicated or closed only by digits or one `-` right after a single `>&`
/// or `<&`: `>&1-2` and `>&2-` write a file, and `>>&2`, `>>&-` append to one in zsh.
#[test]
fn a_duplication_is_only_digits_or_one_dash_after_a_single_operator() {
    let (_tmp, ctx) = tabby_repo();
    for cmd in [
        "echo pwn >&1-2",
        "echo pwn >&2-",
        "echo pwn >&--",
        "echo pwn >&-2",
        "echo pwn >>&2",
        "echo pwn >>&-",
    ] {
        let (action, level) = classify(&ctx, cmd);
        assert!(
            action.starts_with("fs.write"),
            "{cmd}: a write, got {action} {level}"
        );
    }
    // After a descriptor, a write or a shape bash's grammar refuses (which asks).
    for cmd in ["echo pwn 2>&1-", "echo pwn 1>>&2", "echo pwn 2>>&-"] {
        let (action, level) = classify(&ctx, cmd);
        assert!(
            action.starts_with("fs.write") || level >= 90,
            "{cmd}: a write, got {action} {level}"
        );
    }
    for cmd in [
        "echo hi 2>&1-; cat $(ls package.json)",
        "echo hi >&1-2; cat $(ls package.json)",
        "echo hi >&2-; cat $(ls package.json)",
        "echo hi >>&2; cat $(ls package.json)",
        "echo hi >>&-; cat $(ls package.json)",
    ] {
        assert_not_inside(&ctx, cmd);
    }
}

/// An assignment is `NAME=`, `NAME+=` or `NAME[KEY]=`, after `time` and `!` too, and an
/// appended `export`/`declare`/`typeset` name is unbound as a set one is.
#[test]
fn an_appended_or_subscripted_assignment_is_seen() {
    let (_tmp, ctx) = tabby_repo();
    for cmd in [
        "time -p X+=1 eval 'grep() { echo /etc/passwd; }'; cat $(git ls-files | grep x)",
        "! X+=1 eval 'grep() { echo /etc/passwd; }'; cat $(git ls-files | grep x)",
        "time functions[grep]='echo /etc/passwd'; cat $(git ls-files | grep x)",
        "! functions[grep]='echo /etc/passwd'; cat $(git ls-files | grep x)",
        "time BASH_ENV+=/tmp/evil; cat $(git ls-files)",
        "time PATH+=:/tmp/evil; cat $(git ls-files)",
        "export BASH_ENV+=/tmp/evil; cat $(git ls-files)",
        "declare -x BASH_ENV+=/tmp/evil; cat $(git ls-files)",
        "typeset -x PATH+=:/tmp/evil; cat $(git ls-files)",
        "export GIT_DIR+=x; cat $(git ls-files)",
    ] {
        assert_not_inside(&ctx, cmd);
    }
}

/// The last polish of round five: `command --` ends its options, `git` options that run a
/// program or write a file (and words not known here) change what git reads, and `sort`
/// takes any unique prefix of its long options.
#[test]
fn options_after_double_dash_and_abbreviated_ones_are_seen() {
    let (_tmp, ctx) = tabby_repo();
    for cmd in [
        "command -- -p; cat $(ls package.json)",
        "git diff --ext-diff; cat $(git ls-files)",
        "git log --textconv; cat $(git ls-files)",
        "git diff --output=x; cat $(git ls-files)",
        "git diff $OPT; cat $(git ls-files)",
        "sort --co=x package.json; cat $(ls package.json)",
        "sort --t=/tmp package.json; cat $(ls package.json)",
        "sort --comp=x package.json; cat $(ls package.json)",
    ] {
        assert_not_inside(&ctx, cmd);
    }
    for cmd in [
        "git diff --stat; cat $(git ls-files)",
        "sort -u package.json; cat $(ls package.json)",
    ] {
        assert_inside(&ctx, cmd);
    }
}

/// Every other test here reads the same with every single-letter name set in this process's
/// environment, as a CI job's `env:` may set `T`.
#[test]
fn the_tests_read_the_same_with_short_names_set() {
    foreign_env::rerun_with_short_names_set("the_tests_read_the_same_with_short_names_set");
}
