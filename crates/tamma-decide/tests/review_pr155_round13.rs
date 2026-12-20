//! Regression tests for round-13 review findings on PR #155:
//! - H22: Bare `--pretty` is a complete flag (never swallows `-p`/`-U3`/`--raw`); bare `--format`
//!   without `=` floors at 85 (across `log`, `show`, and `stash list`).
//! - H23: Strict explicit-arity `git blame` allowlist (`-C[<n>]`, `-M[<n>]`, `--abbrev=<n>` take
//!   only attached values; no revisions allowed; single existing work-tree path or `-- <path>`).
//! - H24: `git diff --check` is a content-display flag (worktree / `--cached` gated by index
//!   check; any revision -> 85; excluded from `--no-index` and summary-only).
//! - H25: When `--` is present on `git diff`, every pre-`--` positional is a revision; without
//!   `--`, disambiguate as a work-tree path only if it exists and is not 4-40 hex, HEAD-like,
//!   or a loose/packed ref.
//! - L3: Global `~/.gitconfig` and `~/.config/git/config` `insteadOf`/`pushInsteadOf` applied to
//!   configured remotes, through the files they include; unreadable configs fail closed to 101.
//! - L4: `.git/config` cached per classification and capped at 1 MiB / 10k entries -> fail closed
//!   to 101 quickly.
//! - Over-raises: `git diff --stat origin/main...HEAD` and `git log --follow src/main.rs` -> 1.
#![allow(clippy::disallowed_types)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tamma_decide::matrix::command_map_fixtures::everyday_fixture_map;
use tamma_decide::matrix::{
    classify_call_with_map, measure_reads, shipped_matrix, ActionMatrix, CommandMap, MatchContext,
    ShippedLevels, ToolCall,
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
            "tamma-decide-r13-{tag}-{}-{id}",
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

fn git_stdout(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git output");
    assert!(out.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn h22_h23_h24_h25_explicit_arity_check_and_double_dash_disambiguation() {
    let tmp = Tmp::new("h22-h25");
    let home = tmp.p().join("home");
    let run = tmp.p().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(run.join("src")).unwrap();
    std::fs::create_dir_all(run.join("config")).unwrap();
    std::fs::write(run.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(run.join("src/other.rs"), "pub fn other() {}\n").unwrap();
    std::fs::write(
        run.join("config/settings.json"),
        "{\"db_password\":\"hist-placeholder\"}\n",
    )
    .unwrap();
    init_git_repo(&run, Some("https://example.com/repo.git"));
    git_run(
        &run,
        &["add", "src/main.rs", "src/other.rs", "config/settings.json"],
    );
    git_run(&run, &["commit", "-q", "-m", "initial with settings"]);
    let hist_sha = git_stdout(&run, &["rev-parse", "--short=7", "HEAD"]);

    git_run(&run, &["branch", "packedref"]);
    git_run(&run, &["pack-refs", "--all"]);

    git_run(&run, &["rm", "-q", "--cached", "config/settings.json"]);
    std::fs::write(run.join(".gitignore"), "config/settings.json\n").unwrap();
    git_run(&run, &["add", ".gitignore"]);
    git_run(&run, &["commit", "-q", "-m", "remove settings from index"]);
    std::fs::write(run.join("src/main.rs"), "fn main() { println!(\"v2\"); }\n").unwrap();
    git_run(&run, &["add", "src/main.rs"]);
    git_run(&run, &["commit", "-q", "-m", "update main"]);

    // H25 setup: create files named after the commit SHA and the packed ref!
    std::fs::write(run.join(&hist_sha), "").unwrap();
    std::fs::write(run.join("packedref"), "").unwrap();

    let c = MatchContext::for_run(&run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&run)
        .with_home_dir(&home)
        .with_log_fallbacks(false)
        .with_walk_budget(std::time::Duration::from_secs(600));

    // H22: bare `--pretty` must NOT swallow `-p`/`-U3`/`--raw`; bare `--format` -> 85.
    floor_with(
        &c,
        "H22 bare --pretty and bare --format -> 85",
        85,
        &[
            "git log --pretty -p",
            "git log --pretty -U3",
            "git log --pretty -p -- config",
            "git log --pretty --raw",
            "git log --format -p",
            "git log --format '%h %s'",
            "git show --stat --pretty -p HEAD~1",
            "git show -s --pretty -p HEAD~1",
            "git show -s --format -p HEAD~1",
            "git stash list --pretty -p",
            "git stash list --format -p",
        ],
    );

    // H23: `git blame` `-C`/`-M`/`--abbrev` are attached-only; no revisions allowed.
    floor_with(
        &c,
        "H23 git blame attached-only arity and no revisions -> 85",
        85,
        &[
            "git blame -C HEAD~1 -- config/settings.json",
            "git blame -M HEAD~1 -- config/settings.json",
            "git blame --abbrev HEAD~1 -- config/settings.json",
            "git blame --abbrev=8 HEAD~1 -- config/settings.json",
            "git blame -C HEAD~2 src/main.rs",
            "git blame -M HEAD~2 src/main.rs",
            "git blame -S /tmp/revs src/main.rs",
            "git blame HEAD~1 -- src/main.rs",
            "git blame -- src/main.rs src/other.rs",
        ],
    );

    // H24: `git diff --check` with any revision (or `--no-index`) -> 85 even when index is clean.
    floor_with(
        &c,
        "H24 git diff --check with revision or --no-index -> 85",
        85,
        &[
            "git diff --check HEAD~2 HEAD~1",
            "git diff --check HEAD~1",
            "git diff --no-index --check src/main.rs src/other.rs",
        ],
    );

    // H25: positionals before `--` are ALWAYS revisions; hex SHAs & packed refs without `--` -> 85.
    let p_sha_cfg = format!("git diff {hist_sha} -- config");
    let p_sha_dd = format!("git diff {hist_sha} --");
    let p_sha_cw = format!("git diff --color-words {hist_sha} -- .");
    let p_sha_wd = format!("git diff --word-diff {hist_sha} -- config");
    let p_sha_bare = format!("git diff {hist_sha}");
    floor_with(
        &c,
        "H25 pre-`--` positionals, hex SHAs, and packed refs -> 85",
        85,
        &[
            &p_sha_cfg,
            &p_sha_dd,
            &p_sha_cw,
            &p_sha_wd,
            &p_sha_bare,
            "git diff packedref -- config",
            "git diff packedref",
        ],
    );

    // Clean index: valid allowlisted forms + over-raise fixes stay low!
    table_with(
        &c,
        "R13 allowlisted forms and over-raise fixes stay low",
        &[
            ("git log --pretty -5", "git.read", 0),
            ("git log --pretty=oneline -5", "git.read", 0),
            ("git log -5 --format='%h %s'", "git.read", 0),
            ("git log --follow src/main.rs", "git.read", 0),
            ("git log --follow --oneline -- src/main.rs", "git.read", 0),
            ("git show -s --pretty HEAD~1", "git.read", 0),
            ("git show -s --format=%s HEAD~1", "git.read", 0),
            ("git stash list --pretty", "git.stash", 25),
            ("git stash list --format=%gd", "git.stash", 25),
            ("git diff src/main.rs", "git.read", 0),
            ("git diff --check", "git.read", 0),
            ("git diff --cached --check", "git.read", 0),
            ("git diff --check --stat", "git.read", 0),
            ("git diff --stat origin/main...HEAD", "git.read", 0),
            ("git diff --name-only origin/main..HEAD", "git.read", 0),
            ("git diff --numstat main HEAD", "git.read", 0),
            ("git blame src/main.rs", "git.read", 0),
            ("git blame -L 1,5 src/main.rs", "git.read", 0),
            (
                "git blame -L1,5 --date short -C30 -M20 --abbrev=8 -w --show-email --show-name --show-number --show-stats src/main.rs",
                "git.read",
                0,
            ),
            ("git blame --porcelain -- src/main.rs", "git.read", 0),
            ("git blame -C -- src/main.rs", "git.read", 0),
        ],
    );

    // H24 with tracked `.env` in index: `git diff --check`, `--cached --check`, `--check --stat` -> 85!
    std::fs::write(run.join(".env"), "API_KEY=crlf-val\r\n").unwrap();
    git_run(&run, &["add", "-f", ".env"]);
    floor_with(
        &c,
        "H24 git diff --check with tracked .env -> 85",
        85,
        &[
            "git diff --check",
            "git diff --cached --check",
            "git diff --check --stat",
        ],
    );
}

#[test]
fn l3_global_and_xdg_gitconfig_insteadof_and_fail_closed() {
    let tmp = Tmp::new("l3");
    let home = tmp.p().join("home");
    let proj = tmp.p().join("proj");
    let run = proj.join("worktrees/run-1");
    let outside = tmp.p().join("outside13");
    std::fs::create_dir_all(home.join(".config/git")).unwrap();
    std::fs::create_dir_all(&run).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(run.join("README.md"), "ok\n").unwrap();

    init_git_repo(&run, Some("https://example.com/repo.git"));
    git_run(&run, &["add", "README.md"]);
    git_run(&run, &["commit", "-q", "-m", "init"]);
    git_run(&run, &["remote", "add", "gl", "git@gitlab.com:x/y.git"]);
    git_run(
        &run,
        &[
            "remote",
            "add",
            "pushonly",
            "https://push-only.example.com/r.git",
        ],
    );

    // `~/.gitconfig` rewrites `git@gitlab.com:x/` to outside path via `insteadOf`.
    std::fs::write(
        home.join(".gitconfig"),
        format!(
            "[url \"{}/\"]\n\tinsteadOf = git@gitlab.com:x/\n",
            slashed(&outside)
        ),
    )
    .unwrap();
    // `~/.config/git/config` rewrites `https://push-only.example.com/` via `pushInsteadOf`.
    std::fs::write(
        home.join(".config/git/config"),
        format!(
            "[url \"{}/\"]\n\tpushInsteadOf = https://push-only.example.com/\n",
            slashed(&outside)
        ),
    )
    .unwrap();

    let c = MatchContext::for_run(&run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&proj)
        .with_home_dir(&home)
        .with_log_fallbacks(false)
        .with_walk_budget(std::time::Duration::from_secs(600));

    // L3: `gl` rewrites to outside via `~/.gitconfig` -> 101 for fetch/pull/ls-remote/push!
    floor_with(
        &c,
        "L3 ~/.gitconfig insteadOf -> outside escalates to 101",
        101,
        &[
            "git fetch gl",
            "git ls-remote gl",
            "git pull gl main",
            "git push gl tamma/x",
            "git fetch --all",
        ],
    );
    // L3: XDG `pushInsteadOf` -> fetch stays 3, push escalates to 101!
    table_with(
        &c,
        "L3 XDG pushInsteadOf leaves fetch low",
        &[("git fetch pushonly", "git.fetch", 3)],
    );
    floor_with(
        &c,
        "L3 XDG pushInsteadOf escalates push to 101",
        101,
        &["git push pushonly tamma/x"],
    );

    // Unrelated network `origin` stays low when global configs parse cleanly.
    table_with(
        &c,
        "L3 unaffected origin stays low",
        &[
            ("git fetch origin", "git.fetch", 3),
            ("git push origin tamma/x", "git.push.shell", 101),
        ],
    );

    // `[include]` in `~/.gitconfig` is followed as git follows it (tests/git_config_includes.rs).
    // A missing include is skipped, as in git: the network remote stays low.
    std::fs::write(
        home.join(".gitconfig"),
        "[include]\n\tpath = ~/.gitconfig.local\n",
    )
    .unwrap();
    table_with(
        &c,
        "L3 missing [include] in ~/.gitconfig is skipped",
        &[
            ("git fetch origin", "git.fetch", 3),
            ("git pull origin main", "git.pull", 40),
            ("git ls-remote origin", "git.fetch", 3),
            ("git push origin tamma/x", "git.push.shell", 101),
        ],
    );

    // An include Tamma cannot read (here a folder) fails closed.
    std::fs::create_dir_all(home.join(".gitconfig.local")).unwrap();
    floor_with(
        &c,
        "L3 unreadable [include] in ~/.gitconfig fails closed to 101",
        101,
        &[
            "git fetch origin",
            "git pull origin main",
            "git ls-remote origin",
            "git push origin tamma/x",
        ],
    );
}

#[test]
fn l4_oversized_git_config_fails_closed_fast() {
    let tmp = Tmp::new("l4");
    let home = tmp.p().join("home");
    let run = tmp.p().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("README.md"), "ok\n").unwrap();
    init_git_repo(&run, Some("https://example.com/repo.git"));
    git_run(&run, &["add", "README.md"]);
    git_run(&run, &["commit", "-q", "-m", "init"]);

    // Construct a > 1.2 MiB `.git/config` with thousands of remotes and insteadOf rules.
    let cfg_path = run.join(".git/config");
    let mut cfg = std::fs::read_to_string(&cfg_path).unwrap();
    for i in 0..12_000usize {
        cfg.push_str(&format!(
            "[remote \"r{i}\"]\n\turl = https://example.com/org/repo-{i}.git\n[url \"https://m{i}.example.com/\"]\n\tinsteadOf = https://o{i}.example.com/\n"
        ));
    }
    assert!(cfg.len() > 1024 * 1024);
    std::fs::write(&cfg_path, cfg).unwrap();

    // The walks get all the time they want, so the 101 below comes from the size cap and never
    // from a walk deadline passing on a slow runner.
    let c = MatchContext::for_run(&run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&run)
        .with_home_dir(&home)
        .with_log_fallbacks(false)
        .with_walk_budget(Duration::from_secs(600));

    let ((), reads) = measure_reads(|| {
        floor_with(
            &c,
            "L4 >1 MiB .git/config fails closed to 101",
            101,
            &[
                "git fetch --all",
                "git fetch origin",
                "git push origin tamma/x",
            ],
        );
    });
    // "Fast" means the oversized file is refused from its size alone and never read. That
    // holds on any machine, where a wall-clock bound failed on a loaded CI runner.
    let oversized: Vec<_> = reads
        .files_read
        .iter()
        .filter(|(_, bytes)| *bytes > 1024 * 1024)
        .collect();
    assert!(
        oversized.is_empty(),
        "L4 read files over the 1 MiB git config cap: {oversized:?}"
    );
}

/// L4: every `url` and `pushurl` value counts toward `MAX_GIT_CONFIG_ENTRIES` (10k), not only
/// remote names and `insteadOf` rules. Many URLs under one remote, all well under the 1 MiB
/// size cap, must fail closed rather than be walked one by one. No timing involved: the walks
/// get all the time they want.
///
/// The repo has no remote of its own, so the count is exact: one remote (`origin`) plus the
/// URL lines. 10,000 entries is still under the cap and is walked; 10,001 fails closed, for
/// `url` and for `pushurl`.
#[test]
fn l4_url_and_pushurl_values_count_toward_the_entry_cap() {
    for (tag, key, lines, want_over_cap) in [
        ("l4-url-at-cap", "url", 9_999usize, false),
        ("l4-url-over", "url", 10_000, true),
        ("l4-pushurl-at-cap", "pushurl", 9_999, false),
        ("l4-pushurl-over", "pushurl", 10_000, true),
    ] {
        let tmp = Tmp::new(tag);
        let home = tmp.p().join("home");
        let run = tmp.p().join("repo");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&run).unwrap();
        init_git_repo(&run, None);

        let cfg_path = run.join(".git/config");
        let mut cfg = std::fs::read_to_string(&cfg_path).unwrap();
        cfg.push_str(&remote_with_urls(key, "m", lines));
        assert!(
            cfg.len() < 1024 * 1024,
            "{tag}: must stay under the size cap"
        );
        std::fs::write(&cfg_path, cfg).unwrap();

        let c = MatchContext::for_run(&run)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_project_root(&run)
            .with_home_dir(&home)
            .with_log_fallbacks(false)
            .with_walk_budget(Duration::from_secs(600));
        for cmd in [
            "git fetch origin",
            "git fetch --all",
            "git ls-remote origin",
        ] {
            let (id, lv) = bash_with(&c, cmd);
            if want_over_cap {
                assert_eq!(
                    lv, 101,
                    "{tag}: `{cmd}` got {id} ({lv}), want 101 (over the cap)"
                );
            } else {
                assert_eq!(
                    lv, 3,
                    "{tag}: `{cmd}` got {id} ({lv}), want 3 (under the cap)"
                );
            }
        }
    }
}

/// L4: a linked worktree reads `<common>/config` and then `<worktree git dir>/config.worktree`
/// into the same tables, and the cap counts both files together. About 6k URLs in each is
/// under the cap per file and over it in total, so it fails closed. The 4k + 4k control is
/// walked, which shows the 101 comes from the count and not from the worktree layout.
#[test]
fn l4_entry_cap_counts_config_and_config_worktree_together() {
    for (tag, per_file, want_over_cap) in [
        ("l4-wt-over", 6_000usize, true),
        ("l4-wt-under", 4_000, false),
    ] {
        let tmp = Tmp::new(tag);
        let home = tmp.p().join("home");
        let main = tmp.p().join("main");
        let run = tmp.p().join("run");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&main).unwrap();
        std::fs::write(main.join("README.md"), "ok\n").unwrap();
        init_git_repo(&main, None);
        git_run(&main, &["add", "README.md"]);
        git_run(&main, &["commit", "-q", "-m", "init"]);
        git_run(
            &main,
            &["worktree", "add", "-q", "-b", "run", run.to_str().unwrap()],
        );
        let common = main.join(".git");
        let wt_git_dir = PathBuf::from(git_stdout(&run, &["rev-parse", "--absolute-git-dir"]));
        assert_ne!(
            std::fs::canonicalize(&wt_git_dir).unwrap(),
            std::fs::canonicalize(&common).unwrap(),
            "{tag}: the run must be a linked worktree"
        );

        let cfg_path = common.join("config");
        let mut cfg = std::fs::read_to_string(&cfg_path).unwrap();
        cfg.push_str(&remote_with_urls("url", "a", per_file));
        std::fs::write(&cfg_path, cfg).unwrap();
        let wt_cfg = remote_with_urls("url", "b", per_file);
        assert!(wt_cfg.len() < 1024 * 1024, "{tag}: under the size cap");
        std::fs::write(wt_git_dir.join("config.worktree"), wt_cfg).unwrap();

        let c = MatchContext::for_run(&run)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_project_root(&run)
            .with_home_dir(&home)
            .with_log_fallbacks(false)
            .with_walk_budget(Duration::from_secs(600));
        for cmd in ["git fetch origin", "git fetch --all"] {
            let (id, lv) = bash_with(&c, cmd);
            if want_over_cap {
                assert_eq!(
                    lv, 101,
                    "{tag}: `{cmd}` got {id} ({lv}), want 101 (over the cap across both files)"
                );
            } else {
                assert_eq!(
                    lv, 3,
                    "{tag}: `{cmd}` got {id} ({lv}), want 3 (walked, under the cap)"
                );
            }
        }
    }
}

/// `[remote "origin"]` with `lines` `key = https://example.com/<prefix><i>.git` entries.
fn remote_with_urls(key: &str, prefix: &str, lines: usize) -> String {
    let mut out = String::from("[remote \"origin\"]\n");
    for i in 0..lines {
        out.push_str(&format!("\t{key} = https://example.com/{prefix}{i}.git\n"));
    }
    out
}

/// A path as a gitconfig value or subsection may hold it: `\` starts an escape there, so a
/// Windows path is written with `/` (the same path to git). Unchanged on Unix.
fn slashed(p: &std::path::Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}
