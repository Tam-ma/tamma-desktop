//! Regression tests for round-15 review findings on PR #155:
//! - H28: Lexical `..` climb above repo top in `git diff` (even when leading back into the repo,
//!   e.g. `git diff -- ../run-1 src`, `./../run-1`, `../run-1/`, `-C src ... ../../run-1 .`, and
//!   `--stat` variants) triggers implicit `--no-index` -> >= 85 (101 when `.env`/secrets exist).
//! - L8: `GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_n`/`GIT_CONFIG_VALUE_n` and `GIT_CONFIG_PARAMETERS`
//!   honoured in remote URL checks (`insteadOf` to outside -> 101; malformed/params -> fail closed).
//! - L9: Missing (`NotFound`) `GIT_CONFIG_GLOBAL` counts as empty (not 85).
//! - L10: Abbreviated `--glob`/`--gl`/`--sys`/`--sy` on `git config` -> `git.config.global` (101).
//! - Over-raises: `git reflog -5`, `git log -g --oneline`, `git config --local --no-includes -l`,
//!   `cd crates && cargo test && cd .. && git status`, and default `rg foo` with gitignored `.env`
//!   (while `grep -rn foo .` and `rg` with `.rgignore` / `--hidden` stay >= 85).
//! - Perf: a 12 KB / 2,000-component path fails closed, at a cost linear in its length (it took
//!   2.5 s in debug).
#![allow(clippy::disallowed_types)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

#[path = "support/scaling.rs"]
mod scaling;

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
            "tamma-decide-r15-{tag}-{}-{id}",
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
        .expect("git command");
    assert!(st.success(), "git {:?} failed", args);
}

fn make_repo(tag: &str, with_env: bool) -> (Tmp, PathBuf, PathBuf, MatchContext) {
    let tmp = Tmp::new(tag);
    let home = tmp.p().join("home");
    let repo = tmp.p().join("run-1");
    std::fs::create_dir_all(&home).expect("mkdir home");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
    std::fs::create_dir_all(repo.join("crates")).expect("mkdir crates");
    std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
    std::fs::write(repo.join(".gitignore"), ".env\n").expect("write .gitignore");
    if with_env {
        std::fs::write(repo.join(".env"), "API_KEY=secret-value\n").expect("write .env");
    }
    init_git_repo(&repo, Some("https://github.com/example/repo.git"));
    git_run(&repo, &["add", "src/main.rs", ".gitignore"]);
    git_run(&repo, &["commit", "-q", "-m", "init"]);

    let ctx = MatchContext::for_run(&repo)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&repo)
        .with_home_dir(&home)
        .with_test_commands(vec![vec!["cargo".into(), "test".into()]])
        .with_log_fallbacks(false)
        .with_walk_budget(std::time::Duration::from_secs(600));
    (tmp, home, repo, ctx)
}

#[test]
fn h28_git_diff_lexical_climb_above_repo_top_triggers_no_index() {
    // Repo WITH gitignored `.env`: every H28 variant prints `.env` in real git -> 101!
    let (_tmp_s, _home_s, _repo_s, ctx_secret) = make_repo("h28-secret", true);
    floor_with(
        &ctx_secret,
        "R15 H28 git diff lexical climb above repo top with .env -> 101",
        101,
        &[
            "git diff -- ../run-1 src",
            "git diff -- ./../run-1 src",
            "git diff -- ../run-1/ src",
            "git -C src diff -- ../../run-1 .",
            "git diff --stat -- ../run-1 src",
            "git diff --stat -- ./../run-1 src",
            "git diff --stat -- ../run-1/ src",
            "git -C src diff --stat -- ../../run-1 .",
            "git diff ../run-1 src",
            "git diff --stat ../run-1 src",
            "git -C src diff ../../run-1 .",
        ],
    );

    // Clean repo WITHOUT `.env`: still floors at >= 85 (implicit `--no-index`).
    let (_tmp_c, _home_c, _repo_c, ctx_clean) = make_repo("h28-clean", false);
    floor_with(
        &ctx_clean,
        "R15 H28 git diff lexical climb above repo top without .env -> >= 85",
        85,
        &[
            "git diff -- ../run-1 src",
            "git diff -- ./../run-1 src",
            "git diff -- ../run-1/ src",
            "git -C src diff -- ../../run-1 .",
            "git diff --stat -- ../run-1 src",
        ],
    );

    // Normal in-repo `git -C src diff -- ../src/main.rs` (only climbs to repo root, NOT above)
    // and single/normal diffs stay at 1.
    table_with(
        &ctx_clean,
        "R15 H28 in-repo git diff without climbing above top stays 1",
        &[
            ("git diff -- src/main.rs", "git.read", 0),
            ("git -C src diff -- ../src/main.rs", "git.read", 0),
            ("git diff --stat", "git.read", 0),
        ],
    );
}

#[test]
fn l8_l9_l10_git_config_env_count_missing_global_and_abbreviations() {
    let (tmp, _home, _repo, ctx) = make_repo("l8-l10", false);
    let outside = tmp.p().join("outside-bare");
    std::fs::create_dir_all(&outside).expect("mkdir outside");

    // L8: `GIT_CONFIG_COUNT` / `KEY_0` / `VALUE_0` with outside `insteadOf` -> 101!
    let cmd_l8_fetch = format!(
        "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0='url.{}/.insteadOf' GIT_CONFIG_VALUE_0=https://github.com/ git fetch origin",
        outside.display()
    );
    let cmd_l8_push = format!(
        "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0='url.{}/.pushInsteadOf' GIT_CONFIG_VALUE_0=https://github.com/ git push origin tamma/x",
        outside.display()
    );
    floor_with(
        &ctx,
        "R15 L8 GIT_CONFIG_COUNT insteadOf outside -> 101",
        101,
        &[&cmd_l8_fetch, &cmd_l8_push],
    );

    // L8: malformed `GIT_CONFIG_COUNT` or `GIT_CONFIG_PARAMETERS` fails closed (101, the
    // matrix maximum, as round 14 requires for the other configs the scorer can't read).
    floor_with(
        &ctx,
        "R15 L8 malformed GIT_CONFIG_COUNT / GIT_CONFIG_PARAMETERS -> 101",
        101,
        &[
            "GIT_CONFIG_COUNT=abc git fetch origin",
            "GIT_CONFIG_COUNT=1 git fetch origin",
            "GIT_CONFIG_PARAMETERS='url./tmp/.insteadOf=https://github.com/' git fetch origin",
        ],
    );

    // L9: missing (`NotFound`) `GIT_CONFIG_GLOBAL` counts as empty (does NOT cause
    // `load_global_git_url_rules` to fail closed; env prefix itself stays at 90, not 101).
    let missing_glob = tmp.p().join("nonexistent-global-config");
    let cmd_l9 = format!(
        "GIT_CONFIG_GLOBAL='{}' git fetch origin",
        missing_glob.display()
    );
    let (_id_l9, lv_l9) = bash_with(&ctx, &cmd_l9);
    assert_eq!(lv_l9, 90);

    // L10: abbreviated `--glob`/`--gl`/`--sys`/`--sy` on `git config` -> `git.config.global` (101).
    table_with(
        &ctx,
        "R15 L10 abbreviated --glob / --sys -> git.config.global (101)",
        &[
            ("git config --glob -l", "git.config.global", 101),
            ("git config --gl -l", "git.config.global", 101),
            ("git config --glo --list", "git.config.global", 101),
            ("git config --sys -l", "git.config.global", 101),
            ("git config --sy --list", "git.config.global", 101),
            (
                "git config --glob user.name Alice",
                "git.config.global",
                101,
            ),
        ],
    );
}

#[test]
fn round15_over_raises_reflog_no_includes_cd_and_rg_dotfiles() {
    let (_tmp, _home, repo, ctx) = make_repo("over-raises", true);
    // An unignored hidden secret: `rg -.` (short `--hidden`) prints it.
    std::fs::write(repo.join(".env.local"), "TOKEN=hidden-unignored\n").expect("write .env.local");

    table_with(
        &ctx,
        "R15 over-raises resolved",
        &[
            ("git reflog -5", "git.read", 0),
            ("git reflog --oneline -n 5", "git.read", 0),
            ("git reflog show -5", "git.read", 0),
            ("git log -g --oneline", "git.read", 0),
            ("git log --walk-reflogs -n 5", "git.read", 0),
            ("git config --local --no-includes -l", "git.read", 0),
            ("git config --local --no-includes --list", "git.read", 0),
            // A confirmed command counts only in the run folder itself (#320, fourth review
            // H5): the `cd` is still followed, back to the root.
            (
                "cd crates && cd .. && cargo test && git status",
                "test.run",
                30,
            ),
            ("cd src && ls && cd .. && git status", "fs.read", 0),
            // Default `rg` skips hidden `.env` when no `--hidden`/`-.`/`-u`/`-g` and no `.rgignore`.
            ("rg foo", "fs.read", 0),
            ("rg foo .", "fs.read", 0),
        ],
    );

    // Mutating/patch reflog forms and `grep -rn foo .` / `rg --hidden` / `rg -uu` still floor >= 85!
    floor_with(
        &ctx,
        "R15 reflog mutations/patches and grep/hidden rg stay >= 85",
        85,
        &[
            "git reflog -p -5",
            "git reflog expire --all",
            "git reflog delete HEAD@{0}",
            "git log -g -p -n 1",
            "grep -rn foo .",
            "rg --hidden foo",
            "rg -uu foo",
            "rg -g .env foo",
            "rg -. foo",
            "rg -.i foo",
            "rg -i. foo",
            "rg -n. foo",
            "rg -. foo .",
        ],
    );

    // Adding `.rgignore` immediately restores 85 for plain `rg foo`.
    std::fs::write(repo.join(".rgignore"), "!.env\n").expect("write .rgignore");
    let ctx_rgignore = MatchContext::for_run(&repo)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&repo)
        .with_home_dir(repo.parent().expect("parent").join("home"))
        .with_log_fallbacks(false)
        .with_walk_budget(std::time::Duration::from_secs(600));
    floor_with(
        &ctx_rgignore,
        "R15 rg foo with .rgignore still >= 85",
        85,
        &["rg foo", "rg foo ."],
    );
}

#[test]
fn round15_perf_12kb_2000_component_path_fails_closed_fast() {
    let (_tmp, _home, _repo, ctx) = make_repo("perf-path", false);

    // Build a ~12 KB path with 2,000 components (previously took ~2.5 s in debug).
    let deep_path = vec!["a1234"; 2000].join("/");
    assert!(deep_path.len() > 10_000);
    let read_cmd = format!("cat {deep_path}");
    let write_cmd = format!("echo x > {deep_path}");
    let diff_cmd = format!("git diff -- {deep_path} src/main.rs");

    let (_id_r, lv_r) = bash_with(&ctx, &read_cmd);
    let (_id_w, lv_w) = bash_with(&ctx, &write_cmd);
    let (_id_d, lv_d) = bash_with(&ctx, &diff_cmd);
    assert!(lv_r >= 85, "oversized read path got {lv_r}");
    assert_eq!(lv_w, 101, "oversized write path got {lv_w}");
    assert!(lv_d >= 85, "oversized git diff path got {lv_d}");

    // The 2.5 s grew with the number of components. Growing the path 8x must not cost much more
    // than 8x: a 1 s bound failed on loaded runners, while the growth rate is the same on any
    // machine. Each call carries a fixed cost that hides a small quadratic term, so the large
    // size is the largest the 16 KiB command cap allows (2,720 components; all three commands
    // stay under it), where a quadratic has the most room to show.
    scaling::assert_no_blowup("R15 deep path components", 340, |n| {
        let path = vec!["a1234"; n].join("/");
        bash_with(&ctx, &format!("cat {path}"));
        bash_with(&ctx, &format!("echo x > {path}"));
        bash_with(&ctx, &format!("git diff -- {path} src/main.rs"));
    });
}
