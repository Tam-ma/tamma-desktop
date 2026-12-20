//! Regression tests for round-12 review findings on PR #155:
//! - H20: Strict per-subcommand allowlists for git history-content readers (`log`, `show`,
//!   `diff`, `diff-tree`, `diff-index`, `diff-files`, `whatchanged`, `range-diff`,
//!   `format-patch`, `cat-file`, `archive`, `bundle`, `notes`, `grep`, `blame` with rev).
//!   Closes `-U`/`--unified`/`--binary`/`-W`/`--oneline`/`--raw`/blob-SHA/tag routes.
//! - H21: Tracked-secret content checks via `.git/index` for worktree `git diff`,
//!   `git diff --cached`/`--staged`, `git status -v`/`-vv`, `git commit -v`/`--dry-run` with `-v`,
//!   plus strict allowlists for `git stash list` and `git stash show`. Also fixes the
//!   `git diff src/main.rs` worktree-path over-raise.
//! - L1: Configured remote `url`/`pushurl` (including `url.<base>.insteadOf`/`pushInsteadOf`)
//!   resolved from `.git/config`: local/`file://` outside project -> 101 for push/fetch/pull/
//!   ls-remote (including `git fetch --all`), inside project -> 85, network URL -> unchanged.
//! - L2: `git push --recurse-submodules=*` other than `no`/`check` -> 85.
#![allow(clippy::disallowed_types)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use tamma_decide::matrix::command_map_fixtures::everyday_fixture_map;
use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, ActionMatrix, CommandMap, MatchContext, ShippedLevels,
    ToolCall,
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

fn matrix() -> &'static ActionMatrix {
    shipped_matrix()
}

fn bash_with(c: &MatchContext, cmd: &str) -> (String, u8) {
    let r = classify_fixture(
        matrix(),
        c,
        &ToolCall::Bash {
            command: cmd.into(),
        },
    );
    (r.action_id, r.level)
}

fn floor_with(c: &MatchContext, label: &str, min_level: u8, cmds: &[&str]) {
    let mut bad = Vec::new();
    for cmd in cmds {
        let (id, lv) = bash_with(c, cmd);
        if lv < min_level {
            bad.push(format!(
                "  {cmd:?}\n    got {id} ({lv}), want >= {min_level}"
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "[{label}] {} failure(s):\n{}",
        bad.len(),
        bad.join("\n")
    );
}

fn table_with(c: &MatchContext, label: &str, cases: &[(&str, &str, u8)]) {
    let mut bad = Vec::new();
    for (cmd, want_id, want_lv) in cases {
        let (got_id, got_lv) = bash_with(c, cmd);
        if got_id != *want_id || got_lv != *want_lv {
            bad.push(format!(
                "  {cmd:?}\n    got  {got_id} ({got_lv})\n    want {want_id} ({want_lv})"
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "[{label}] {} mismatch(es):\n{}",
        bad.len(),
        bad.join("\n")
    );
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "tamma-decide-r12-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("mkdir tmp");
        Self(p)
    }
    fn p(&self) -> &Path {
        &self.0
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn init_git_repo(dir: &Path, origin_url: Option<&str>) {
    let status = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(dir)
        .status()
        .expect("git init");
    assert!(status.success(), "git init failed in {}", dir.display());
    if let Some(url) = origin_url {
        let st = Command::new("git")
            .args(["remote", "add", "origin", url])
            .current_dir(dir)
            .status()
            .expect("git remote add");
        assert!(st.success(), "git remote add origin failed");
    }
}

fn git_run(dir: &Path, args: &[&str]) {
    let st = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Tamma Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Tamma Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .status()
        .unwrap_or_else(|e| panic!("git {args:?} failed to spawn: {e}"));
    assert!(st.success(), "git {args:?} failed in {}", dir.display());
}

#[test]
fn h20_git_history_content_allowlist_closes_patch_flags_oneline_raw_and_blobs() {
    let tmp = Tmp::new("h20");
    let home = tmp.p().join("home");
    let run = tmp.p().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(run.join("src")).unwrap();
    std::fs::write(run.join("src/main.rs"), "fn main() {}\n").unwrap();
    init_git_repo(&run, Some("https://example.com/repo.git"));

    // Setup matching H20: commit `.env`, then `git rm --cached .env`, ignore it, and commit
    // so the current `.git/index` is clean while `.env` remains in history.
    std::fs::write(run.join(".env"), "API_KEY=test-placeholder\n").unwrap();
    git_run(&run, &["add", "src/main.rs", ".env"]);
    git_run(&run, &["commit", "-q", "-m", "initial with env"]);
    git_run(&run, &["rm", "-q", "--cached", ".env"]);
    std::fs::write(run.join(".gitignore"), ".env\n").unwrap();
    git_run(&run, &["add", ".gitignore"]);
    git_run(&run, &["commit", "-q", "-m", "remove env from index"]);
    std::fs::write(run.join("src/main.rs"), "fn main() { println!(\"ok\"); }\n").unwrap();
    git_run(&run, &["add", "src/main.rs"]);
    git_run(&run, &["commit", "-q", "-m", "update main"]);

    let c = MatchContext::for_run(&run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&run)
        .with_home_dir(&home)
        .with_log_fallbacks(false)
        .with_walk_budget(std::time::Duration::from_secs(600));

    // Every non-allowlisted option / blob-ref / content-printing git command MUST floor at >= 85.
    floor_with(
        &c,
        "H20 patch-implying flags, --oneline, --raw, blob SHAs/tags, and content subcommands -> >= 85",
        85,
        &[
            // `git log` disallowed options
            "git log -U1",
            "git log --unified=0",
            "git log -U0 --oneline",
            "git log --oneline -U0 -- src",
            "git log --raw --oneline",
            "git log --raw",
            "git log --binary",
            "git log -W",
            "git log --function-context",
            "git log --word-diff",
            "git log --color-words",
            // `git show` without diff-suppressor or with non-HEAD rev (blob SHA / tag / branch)
            "git show --oneline HEAD~2",
            "git show --format=%s HEAD~2",
            "git show --stat -U0 HEAD~2",
            "git show -s f27907d",
            "git show --stat f27907d",
            "git show --name-only f27907d",
            "git show -s t",
            "git show --stat main",
            "git show --stat HEAD~1:src/main.rs",
            // `git diff` disallowed options or colon object-spec revisions with --stat
            "git diff --stat -U3 HEAD~2 HEAD~1",
            "git diff --stat --binary HEAD~2",
            "git diff --stat -W HEAD~2",
            "git diff --raw HEAD~2 HEAD~1",
            "git diff --stat HEAD~1:src/main.rs",
            // Content-printing git plumbing/porcelain subcommands
            "git diff-tree -p HEAD",
            "git diff-tree --stat HEAD",
            "git diff-index HEAD",
            "git diff-files",
            "git whatchanged",
            "git range-diff HEAD~2..HEAD~1 HEAD~1..HEAD",
            "git format-patch -1 HEAD",
            "git cat-file -p HEAD",
            "git archive HEAD",
            "git bundle create out.bundle HEAD",
            "git notes show HEAD",
            "git grep API_KEY HEAD~2",
            "git blame HEAD~2 src/main.rs",
            "git blame HEAD~2 -- src/main.rs",
        ],
    );

    // Exact allowlisted summary forms stay low (1).
    table_with(
        &c,
        "H20 allowlisted git summary forms stay at 1",
        &[
            ("git log", "git.read", 0),
            ("git log --oneline -20", "git.read", 0),
            ("git log --stat --no-merges --first-parent --reverse", "git.read", 0),
            (
                "git log --graph --decorate --all --branches --author=Tamma --since=2020-01-01 --format=%H",
                "git.read",
                0,
            ),
            ("git log --oneline origin/main..HEAD", "git.read", 0),
            ("git show --stat HEAD", "git.read", 0),
            ("git show --stat HEAD~1", "git.read", 0),
            ("git show --name-only 'HEAD^'", "git.read", 0),
            ("git show --name-status HEAD~2", "git.read", 0),
            ("git show --shortstat HEAD", "git.read", 0),
            ("git show --numstat HEAD", "git.read", 0),
            ("git show -s HEAD", "git.read", 0),
            ("git show --no-patch HEAD", "git.read", 0),
            ("git show -s --format=%s HEAD~1", "git.read", 0),
            ("git show -s --oneline HEAD~1", "git.read", 0),
            ("git diff --stat", "git.read", 0),
            ("git diff --stat HEAD~1", "git.read", 0),
            ("git diff --stat origin/main", "git.read", 0),
            ("git diff --name-only HEAD~2..HEAD", "git.read", 0),
            ("git diff --name-status HEAD~1...HEAD", "git.read", 0),
            ("git diff --shortstat", "git.read", 0),
            ("git diff --numstat", "git.read", 0),
            ("git diff --check", "git.read", 0),
            ("git blame src/main.rs", "git.read", 0),
        ],
    );
}

#[test]
fn h21_worktree_index_stash_diff_checks_and_path_disambiguation() {
    let tmp = Tmp::new("h21");
    let home = tmp.p().join("home");
    let run = tmp.p().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(run.join("src")).unwrap();
    std::fs::write(run.join("src/main.rs"), "fn main() {}\n").unwrap();
    init_git_repo(&run, Some("https://example.com/repo.git"));
    git_run(&run, &["add", "src/main.rs"]);
    git_run(&run, &["commit", "-q", "-m", "clean init"]);

    let c = MatchContext::for_run(&run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&run)
        .with_home_dir(&home)
        .with_log_fallbacks(false)
        .with_walk_budget(std::time::Duration::from_secs(600));

    // 1. Clean index: work-tree diffs (including existing pathspec `git diff src/main.rs`),
    //    `git status -v`/`-vv`, `git commit -v`, and summary `stash list`/`show` stay low!
    table_with(
        &c,
        "H21 clean index allows worktree diff (incl. existing pathspec), status -v, commit -v, summary stash",
        &[
            ("git diff", "git.read", 0),
            ("git diff src/main.rs", "git.read", 0),
            ("git diff -- src/main.rs", "git.read", 0),
            ("git diff --cached", "git.read", 0),
            ("git diff --staged", "git.read", 0),
            ("git diff --color-words", "git.read", 0),
            ("git status", "git.read", 0),
            ("git status -v", "git.read", 0),
            ("git status -vv", "git.read", 0),
            ("git commit -a -v --dry-run", "git.commit.shell", 101),
            ("git commit -v -m msg", "git.commit.shell", 101),
            ("git stash list", "git.stash", 25),
            ("git stash list --oneline", "git.stash", 25),
            ("git stash list --format=%gd:%gs", "git.stash", 25),
            ("git stash show --stat", "git.stash", 25),
            ("git stash show --name-only", "git.stash", 25),
        ],
    );

    // 2. Non-allowlisted diff/stash options ALWAYS floor at >= 85 even when index is clean.
    floor_with(
        &c,
        "H21 non-allowlisted diff and stash options always >= 85",
        85,
        &[
            "git diff -U9999",
            "git diff --stat -U9999",
            "git diff --staged --stat -U3",
            "git diff --binary",
            "git diff -W",
            "git diff nonexistent_rev",
            "git stash list -p",
            "git stash list -p -m",
            "git stash list --cc",
            "git stash list -U3",
            "git stash show",
            "git stash show -p",
            "git stash show --stat -U3",
        ],
    );

    // 3. Track `.env` in `.git/index`: every content-printing worktree/index diff, status -v,
    //    and commit -v MUST floor at >= 85.
    std::fs::write(run.join(".env"), "DB_PASS=initial\n").unwrap();
    git_run(&run, &["add", "-f", ".env"]);
    git_run(&run, &["commit", "-q", "-m", "track env"]);
    std::fs::write(run.join(".env"), "DB_PASS=updated\n").unwrap();

    floor_with(
        &c,
        "H21 tracked .env floors diff, status -v/-vv, and commit -v/--dry-run at 85",
        85,
        &[
            "git diff",
            "git diff src/main.rs",
            "git diff -U9999",
            "git diff --word-diff",
            "git diff --color-words",
            "git diff --stat -U9999",
            "git diff --cached",
            "git diff --staged",
            "git diff --staged --stat -U3",
            "git status -v",
            "git status -vv",
            "git status --verbose",
            "git commit -a -v --dry-run",
            "git commit -v -m msg",
            "git commit --verbose --dry-run",
            "git stash list -p",
            "git stash list -p -m",
            "git stash list --cc",
        ],
    );

    // Summary-only forms stay at 1 even when `.env` is tracked.
    table_with(
        &c,
        "H21 summary-only forms stay 1 even with tracked .env",
        &[
            ("git status", "git.read", 0),
            ("git diff --stat", "git.read", 0),
            ("git diff --stat --cached", "git.read", 0),
            ("git log --oneline -20", "git.read", 0),
            ("git show --stat HEAD", "git.read", 0),
        ],
    );
}

/// Builds the L1 repo: `run` inside `proj`, with the remotes the L1 cases name.
#[allow(clippy::unwrap_used)]
fn l1_fixture() -> (Tmp, PathBuf, PathBuf, PathBuf) {
    let tmp = Tmp::new("l1-l2");
    let home = tmp.p().join("home");
    let proj = tmp.p().join("proj");
    let run = proj.join("worktrees/run-1");
    let outside_bare = tmp.p().join("outside12/bare.git");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&run).unwrap();
    std::fs::create_dir_all(&outside_bare).unwrap();
    std::fs::create_dir_all(run.join("local-bare.git")).unwrap();
    std::fs::write(run.join("README.md"), "ok\n").unwrap();

    init_git_repo(&run, Some("https://example.com/repo.git"));
    git_run(&run, &["add", "README.md"]);
    git_run(&run, &["commit", "-q", "-m", "init"]);

    // Add configured remotes covering every L1 case:
    // - `loc`: relative local path outside project (`../../../outside12/bare.git`)
    // - `fileout`: `file://` URL outside project
    // - `pushout`: network fetch `url` + outside local `pushurl`
    // - `inproj`: local path inside project (`./local-bare.git`)
    // - `rewr`: network `url` rewritten to outside local path via `url.<base>.insteadOf`
    let fileout_url = format!("file://{}", outside_bare.display());
    git_run(
        &run,
        &["remote", "add", "loc", "../../../outside12/bare.git"],
    );
    git_run(&run, &["remote", "add", "fileout", &fileout_url]);
    git_run(
        &run,
        &[
            "remote",
            "add",
            "pushout",
            "https://example.com/pushout.git",
        ],
    );
    git_run(
        &run,
        &[
            "remote",
            "set-url",
            "--push",
            "pushout",
            "../../../outside12/bare.git",
        ],
    );
    git_run(&run, &["remote", "add", "inproj", "./local-bare.git"]);
    git_run(
        &run,
        &[
            "remote",
            "add",
            "rewr",
            "https://rewritten.example.com/bare.git",
        ],
    );
    // Write a clean `[url "../../../outside12/"]` section into `.git/config`.
    let cfg_path = run.join(".git/config");
    let mut cfg_text = std::fs::read_to_string(&cfg_path).unwrap();
    cfg_text.push_str(
        "\n[url \"../../../outside12/\"]\n\tinsteadOf = https://rewritten.example.com/\n",
    );
    std::fs::write(&cfg_path, cfg_text).unwrap();

    (tmp, home, proj, run)
}

#[test]
fn l1_configured_remote_urls_and_l2_recurse_submodules() {
    let (_tmp, home, proj, run) = l1_fixture();
    // This test checks what the remote walk finds, not how fast it is: a slow runner must not
    // run out of the 150 ms walk deadline (Windows CI run 50568038613).
    let c = MatchContext::for_run(&run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&proj)
        .with_home_dir(&home)
        .with_log_fallbacks(false)
        .with_walk_budget(std::time::Duration::from_secs(600));

    // L1: configured outside local / file:// / insteadOf remotes -> 101 for push/fetch/pull/ls-remote
    // and for `git fetch --all`.
    floor_with(
        &c,
        "L1 configured outside remote URLs -> 101",
        101,
        &[
            "git fetch loc",
            "git ls-remote loc",
            "git fetch --all",
            "git pull loc main",
            "git push loc tamma/x",
            "git add -A && git commit -m x && git push loc tamma/x",
            "git fetch fileout",
            "git ls-remote fileout",
            "git pull fileout main",
            "git push fileout tamma/x",
            "git push pushout tamma/x",
            "git fetch rewr",
            "git pull rewr main",
            "git ls-remote rewr",
            "git push rewr tamma/x",
        ],
    );

    // L1: configured inside-project local remote -> 85 (not 101). A push from the agent's
    // shell is `git.push.shell` (101) wherever it goes (repo-hygiene PR 5).
    assert_eq!(
        bash_with(&c, "git push inproj tamma/x"),
        ("git.push.shell".to_owned(), 101)
    );
    for cmd in [
        "git fetch inproj",
        "git pull inproj main",
        "git ls-remote inproj",
    ] {
        let (id, lv) = bash_with(&c, cmd);
        assert_eq!(
            lv, 85,
            "L1 inside-project local remote `{cmd}` got {id} ({lv}), want 85"
        );
    }

    // L1: network URL remotes stay low (`origin` and `pushout` on fetch).
    table_with(
        &c,
        "L1 network URL remotes stay low",
        &[
            ("git fetch origin", "git.fetch", 3),
            ("git pull origin main", "git.pull", 40),
            ("git ls-remote origin", "git.fetch", 3),
            ("git push origin tamma/x", "git.push.shell", 101),
            ("git fetch pushout", "git.fetch", 3),
        ],
    );

    // L2: `git push --recurse-submodules=*` other than `no`/`check` -> 85; `no`/`check` stay 60.
    floor_with(
        &c,
        "L2 git push --recurse-submodules other than no/check -> 85",
        85,
        &[
            "git push --recurse-submodules=on-demand origin tamma/x",
            "git push --recurse-submodules=only origin tamma/x",
            "git push --recurse-submodules on-demand origin tamma/x",
            "git push --recurse-submodules only origin tamma/x",
            "git push --recurse-submodules origin tamma/x",
        ],
    );
    table_with(
        &c,
        "L2 git push deferred from initial map -> 85",
        &[
            (
                "git push --recurse-submodules=no origin tamma/x",
                "git.push.shell",
                101,
            ),
            (
                "git push --recurse-submodules=check origin tamma/x",
                "git.push.shell",
                101,
            ),
        ],
    );
}

/// A classification whose shared walk deadline has passed must not score a configured remote
/// that leads outside the project lower than one it had time to read. Windows CI run
/// 50568038613 scored `git fetch --all` at 85 when the deadline passed before the
/// configured-remote walk of `--all` began.
#[test]
fn l1_outside_remote_stays_101_when_the_walk_deadline_has_passed() {
    let (_tmp, home, proj, run) = l1_fixture();
    let c = MatchContext::for_run(&run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&proj)
        .with_home_dir(&home)
        .with_log_fallbacks(false)
        .with_walk_budget(std::time::Duration::ZERO);
    floor_with(
        &c,
        "L1 outside remotes with no walk time left -> 101",
        101,
        &[
            "git fetch --all",
            "git fetch",
            "git fetch loc",
            "git pull loc main",
        ],
    );
}
