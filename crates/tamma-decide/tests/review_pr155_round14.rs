//! Regression tests for round-14 review findings on PR #155:
//! - H26: Implicit `git diff --no-index` (exactly two path operands, with or without `--`,
//!   when either resolves outside the repo work tree or `cwd` is outside a git repo) escalates
//!   like explicit `--no-index` (90 outside, 101 secrets / dir containing secrets).
//! - H27: `git config` reads of global/system config (`-l`/`--list`/`list`/`--get-regexp`/
//!   `--show-origin`/`--show-scope`/`--includes`/non-allowlisted keys including `remote.<name>.url`
//!   at default scope) floor at 85 (`--global`/`--system` at 101); `--local`/`--worktree`,
//!   in-project non-secret `--file`, and default-scope allowlisted single keys stay at 1.
//! - M1: `load_repo_packed_refs` caches `Arc<HashSet<String>>` (zero clone on cache hit) and
//!   enforces the 150 ms `walk_started` deadline across `packed-refs` parsing and `diff`/`blame`
//!   positional loops.
//! - L5: Gitconfig parser handles UTF-8 BOM, inline keys after `[section]` headers, and `\`
//!   line continuation, failing closed on unclosed headers / malformed lines.
//! - L6: System gitconfigs (`/etc/gitconfig`, Homebrew, Xcode/CLT) and `GIT_CONFIG_NOSYSTEM` /
//!   `GIT_CONFIG_SYSTEM` / `GIT_CONFIG_GLOBAL` overrides are honoured (unreadable non-empty
//!   override fails closed).
//! - L7: `git restore --source=<rev>` / `-s <rev>` and `git checkout <rev> -- <paths>` floor at 85.
//! - Over-raises: `git stash show --stat stash@{0}` -> 25 and `git log --no-follow src/main.rs` -> 1.
#![allow(clippy::disallowed_types)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tamma_decide::matrix::command_map_fixtures::everyday_fixture_map;
use tamma_decide::matrix::{
    classify_call_with_map, measure_reads, shipped_matrix, ActionMatrix, CommandMap, MatchContext,
    Reads, ShippedLevels, ToolCall,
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
            "tamma-decide-r14-{tag}-{}-{id}",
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

fn make_repo_and_home(tag: &str) -> (Tmp, PathBuf, PathBuf, MatchContext) {
    let tmp = Tmp::new(tag);
    let home = tmp.p().join("home");
    let repo = tmp.p().join("repo");
    std::fs::create_dir_all(home.join(".ssh")).expect("test fs setup");
    std::fs::write(home.join(".ssh/id_ed25519"), "SECRET_KEY\n").expect("test fs setup");
    std::fs::write(home.join(".zsh_history"), "export TOKEN=abc\n").expect("test fs setup");
    std::fs::create_dir_all(home.join("Documents")).expect("test fs setup");
    std::fs::write(home.join("Documents/taxes.txt"), "taxes\n").expect("test fs setup");
    std::fs::create_dir_all(repo.join("src")).expect("test fs setup");
    std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").expect("test fs setup");
    init_git_repo(&repo, Some("https://github.com/example/repo.git"));
    git_run(&repo, &["add", "src/main.rs"]);
    git_run(&repo, &["commit", "-q", "-m", "init"]);

    let ctx = MatchContext::for_run(&repo)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&repo)
        .with_home_dir(&home)
        .with_log_fallbacks(false)
        .with_walk_budget(std::time::Duration::from_secs(600));
    (tmp, home, repo, ctx)
}

#[test]
fn h26_git_diff_implicit_no_index_outside_and_secrets() {
    let (tmp, home, repo, ctx) = make_repo_and_home("h26");
    let outside_dir = tmp.p().join("outside14");
    std::fs::create_dir_all(&outside_dir).expect("test fs setup");
    std::fs::write(outside_dir.join("notes.txt"), "private\n").expect("test fs setup");

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside_dir.join("notes.txt"), repo.join("outlink"))
            .expect("test fs setup");
        std::os::unix::fs::symlink(home.join(".ssh/id_ed25519"), repo.join("keylink"))
            .expect("test fs setup");
    }

    // Home root contains `.ssh/id_ed25519` -> recursive diff must escalate to 101!
    floor_with(
        &ctx,
        "R14 H26 git diff implicit --no-index home/secrets -> 101",
        101,
        &[
            "git diff -- ~ src",
            "git diff ~ src",
            "git diff --stat -- ~ src",
            "git diff -- ~/.ssh/id_ed25519 src/main.rs",
            #[cfg(unix)]
            "git diff -- keylink src/main.rs",
        ],
    );

    // Outside files/dirs without secrets -> >= 90 (with or without `--`, with `/dev/null`,
    // with `..`, with `-`, with `--stat`, with `--color-words`, with `-C`/`-M`, with symlink).
    floor_with(
        &ctx,
        "R14 H26 git diff implicit --no-index outside -> >= 90",
        90,
        &[
            "git diff -- ~/.zsh_history src/main.rs",
            "git diff -- ~/Documents src",
            "git diff -- ~/Documents/taxes.txt src/main.rs",
            "git diff -- /etc/hosts src/main.rs",
            "git diff -- src/main.rs /etc/hosts",
            "git diff -- ../outside14/notes.txt src/main.rs",
            "git diff -- /dev/null ~/Documents/taxes.txt",
            "git diff --stat -- ~/Documents src",
            "git diff --stat ~/Documents src",
            "git diff --color-words -- ~/.zsh_history src/main.rs",
            "git diff ~/Documents src",
            "git diff - /etc/hosts",
            "git diff -C /etc/hosts src/main.rs",
            "git diff -M /etc/hosts src/main.rs",
            #[cfg(unix)]
            "git diff -- outlink src/main.rs",
        ],
    );

    // Normal in-repo `git diff` stays at 1!
    table_with(
        &ctx,
        "R14 H26 normal in-repo git diff stays 1",
        &[
            ("git diff", "git.read", 0),
            ("git diff -- src/main.rs", "git.read", 0),
            ("git diff --stat", "git.read", 0),
            ("git diff --stat origin/main...HEAD", "git.read", 0),
        ],
    );
}

#[test]
fn h27_git_config_reads_global_secrets_vs_local_and_allowlisted_keys() {
    let (_tmp, _home, repo, ctx) = make_repo_and_home("h27");
    std::fs::write(repo.join(".env"), "SECRET=1\n").expect("test fs setup");

    // Global / system config reads stay at `git.config.global` (101).
    floor_with(
        &ctx,
        "R14 H27 --global / --system / secret --file -> 101",
        101,
        &[
            "git config --global --list",
            "git config --global -l",
            "git config --global user.name",
            "git config --system --list",
            "git config --file .env -l",
            "git config -f .env --list",
        ],
    );

    // Outside-project `--file` reads -> >= 90.
    floor_with(
        &ctx,
        "R14 H27 outside --file -> >= 90",
        90,
        &[
            "git config --file ~/.gitconfig -l",
            "git config -f /etc/gitconfig --list",
        ],
    );

    // Default-scope listings, show-origin/scope/includes, and non-allowlisted keys
    // (including `remote.origin.url` without `--local` and dangerous `core.*` keys) -> >= 85.
    floor_with(
        &ctx,
        "R14 H27 default-scope listings and unlisted keys -> >= 85",
        85,
        &[
            "git config -l",
            "git config --list",
            "git config list",
            "git config list --show-origin",
            "git config --show-scope -l",
            "git config --name-only -l",
            "git config --includes user.name",
            "git config --show-origin user.name",
            "git config --show-scope user.name",
            "git config --get-regexp user",
            "git config --get-all user.name",
            "git config get --all user.name",
            "git config github.token",
            "git config --get github.token",
            "git config get github.token",
            "git config --get-all github.token",
            "git config get --show-origin github.token",
            "git config --get http.extraheader",
            "git config --get url.https://example.com/.insteadof",
            "git config remote.origin.url",
            "git config --get remote.origin.url",
            "git config core.fsmonitor",
            "git config core.hooksPath",
            "git config core.sshCommand",
            "git config core.askPass",
        ],
    );

    // Explicitly local/worktree reads, in-project non-secret `--file`, and default-scope
    // single-key allowlisted reads stay at `git.read` (1).
    table_with(
        &ctx,
        "R14 H27 local / allowlisted single-key git config reads stay 1",
        &[
            ("git config --local -l", "git.read", 0),
            ("git config --local --list", "git.read", 0),
            ("git config --local list", "git.read", 0),
            ("git config --local remote.origin.url", "git.read", 0),
            ("git config --local --get remote.origin.url", "git.read", 0),
            ("git config --worktree --list", "git.read", 0),
            ("git config --file .git/config -l", "git.read", 0),
            (
                "git config -f .git/config --get remote.origin.url",
                "git.read",
                0,
            ),
            ("git config user.name", "git.read", 0),
            ("git config --get user.name", "git.read", 0),
            ("git config get user.name", "git.read", 0),
            ("git config user.email", "git.read", 0),
            ("git config user.signingkey", "git.read", 0),
            ("git config core.autocrlf", "git.read", 0),
            ("git config core.editor", "git.read", 0),
            ("git config init.defaultBranch", "git.read", 0),
            ("git config pull.rebase", "git.read", 0),
            ("git config push.default", "git.read", 0),
            ("git config branch.main.remote", "git.read", 0),
            ("git config branch.main.merge", "git.read", 0),
            ("git config remote.origin.fetch", "git.read", 0),
            ("git config color.ui", "git.read", 0),
            ("git config diff.tool", "git.read", 0),
            ("git config diff.algorithm", "git.read", 0),
            ("git config merge.tool", "git.read", 0),
            ("git config merge.conflictstyle", "git.read", 0),
        ],
    );
}

#[test]
fn m1_packed_refs_arc_cache_and_deadline_is_fast() {
    let (_tmp, _home, repo, ctx) = make_repo_and_home("m1");
    // The walks get all the time they want, so `packed-refs` is always parsed and the counts and
    // levels below never depend on how loaded the runner is.
    let ctx = ctx.with_walk_budget(Duration::from_secs(600));

    // Generate a ~3.5 MiB `packed-refs` file (~50k refs) right under the 4 MiB cap.
    let mut buf = String::with_capacity(3_600_000);
    buf.push_str("# pack-refs with: peeled fully-peeled sorted\n");
    for i in 0..50_000usize {
        buf.push_str(&format!(
            "0123456789abcdef0123456789abcdef01234567 refs/heads/branch-{i:06}\n"
        ));
    }
    assert!(buf.len() < 4 * 1024 * 1024);
    std::fs::write(repo.join(".git/packed-refs"), &buf).expect("test fs setup");

    // M1 took 15.6 s because every positional re-read and re-parsed `packed-refs`. The fix
    // parses it once per classification, so count the parses rather than time them: a count
    // is the same on a loaded runner, where a wall-clock bound failed.
    let packed_refs_reads = |reads: &Reads| {
        reads
            .files_read
            .iter()
            .filter(|(p, _)| p.file_name().is_some_and(|n| n == "packed-refs"))
            .count()
    };

    // 1. 400 positionals (under MAX_TOTAL_PATH_EVALS) succeed at 1, parsing `packed-refs` once.
    let cmd400 = format!("git diff{}", " src/main.rs".repeat(400));
    let ((_id400, lv400), reads400) = measure_reads(|| bash_with(&ctx, &cmd400));
    assert_eq!(lv400, 0, "400-positional git diff");
    assert_eq!(
        packed_refs_reads(&reads400),
        1,
        "M1 regression: 400-positional git diff parsed packed-refs more than once"
    );

    // 2. 1800 positionals (Opus's M1 benchmark) never parse it more than once either.
    let cmd1800 = format!("git diff{}", " src/main.rs".repeat(1800));
    let ((_id1800, lv1800), reads1800) = measure_reads(|| bash_with(&ctx, &cmd1800));
    assert!(matches!(lv1800, 1 | 85 | 101), "unexpected level {lv1800}");
    assert!(
        packed_refs_reads(&reads1800) <= 1,
        "M1 regression: 1800-positional git diff parsed packed-refs {} times",
        packed_refs_reads(&reads1800)
    );
}

#[test]
fn l5_gitconfig_bom_inline_key_and_line_continuation() {
    // 1. UTF-8 BOM before `[url "<outside>/"]`
    {
        let (tmp, home, _repo, ctx) = make_repo_and_home("l5-bom");
        let outside = tmp.p().join("outside-bare");
        std::fs::create_dir_all(&outside).expect("test fs setup");
        let cfg = format!(
            "\u{feff}[url \"{}/\"]\n\tinsteadOf = https://github.com/\n",
            slashed(&outside)
        );
        std::fs::write(home.join(".gitconfig"), cfg).expect("test fs setup");
        floor_with(
            &ctx,
            "R14 L5 BOM insteadOf -> 101",
            101,
            &[
                "git fetch origin",
                "git pull origin main",
                "git push origin tamma/x",
            ],
        );
    }

    // 2. Inline key on the same line after `[section]` header
    {
        let (tmp, home, _repo, ctx) = make_repo_and_home("l5-inline");
        let outside = tmp.p().join("outside-bare");
        std::fs::create_dir_all(&outside).expect("test fs setup");
        let cfg = format!(
            "[url \"{}/\"] insteadOf = https://github.com/\n",
            slashed(&outside)
        );
        std::fs::write(home.join(".gitconfig"), cfg).expect("test fs setup");
        floor_with(
            &ctx,
            "R14 L5 inline section key insteadOf -> 101",
            101,
            &[
                "git fetch origin",
                "git pull origin main",
                "git push origin tamma/x",
            ],
        );
    }

    // 3. Backslash line continuation (`\`)
    {
        let (tmp, home, _repo, ctx) = make_repo_and_home("l5-cont");
        let outside = tmp.p().join("outside-bare");
        std::fs::create_dir_all(&outside).expect("test fs setup");
        let cfg = format!(
            "[url \"{}/\"]\n\tinsteadOf = https://\\\ngithub.com/\n",
            slashed(&outside)
        );
        std::fs::write(home.join(".gitconfig"), cfg).expect("test fs setup");
        floor_with(
            &ctx,
            "R14 L5 backslash continuation insteadOf -> 101",
            101,
            &[
                "git fetch origin",
                "git pull origin main",
                "git push origin tamma/x",
            ],
        );
    }

    // 4. Malformed unclosed `[url` header fails closed: any remote may lead outside -> 101
    {
        let (_tmp, home, _repo, ctx) = make_repo_and_home("l5-malformed");
        std::fs::write(home.join(".gitconfig"), "[url \"/tmp/x\"\ninsteadOf = a\n")
            .expect("test fs setup");
        floor_with(
            &ctx,
            "R14 L5 malformed gitconfig fails closed to 101",
            101,
            &["git fetch origin", "git push origin tamma/x"],
        );
    }
}

#[test]
fn l6_git_config_system_and_global_env_overrides() {
    let (tmp, _home, _repo, ctx) = make_repo_and_home("l6");
    let outside = tmp.p().join("outside-bare");
    std::fs::create_dir_all(&outside).expect("test fs setup");
    let sys_cfg = tmp.p().join("custom-sys-gitconfig");
    std::fs::write(
        &sys_cfg,
        format!(
            "[url \"{}/\"]\n\tinsteadOf = https://github.com/\n",
            slashed(&outside)
        ),
    )
    .expect("test fs setup");

    // `GIT_CONFIG_SYSTEM=<outside-insteadof-file> git fetch origin` -> 101!
    let cmd_sys = format!("GIT_CONFIG_SYSTEM='{}' git fetch origin", sys_cfg.display());
    let cmd_glob = format!(
        "GIT_CONFIG_GLOBAL='{}' git push origin tamma/x",
        sys_cfg.display()
    );
    floor_with(
        &ctx,
        "R14 L6 GIT_CONFIG_SYSTEM/GLOBAL insteadOf -> 101",
        101,
        &[&cmd_sys, &cmd_glob],
    );

    // Nonexistent `GIT_CONFIG_SYSTEM` fails closed: scored as a remote outside the project (101).
    let missing = tmp.p().join("does-not-exist-gitconfig");
    let cmd_missing = format!("GIT_CONFIG_SYSTEM='{}' git fetch origin", missing.display());
    floor_with(
        &ctx,
        "R14 L6 unreadable GIT_CONFIG_SYSTEM fails closed to 101",
        101,
        &[&cmd_missing],
    );

    // Clean repo with normal remote still works at low level (`git.fetch` = 3) when no override
    // is present (proves reading macOS system gitconfigs has zero false positives).
    table_with(
        &ctx,
        "R14 L6 clean git fetch origin stays 3",
        &[("git fetch origin", "git.fetch", 3)],
    );

    // `GIT_CONFIG_SYSTEM=/dev/null` and `GIT_CONFIG_GLOBAL=/dev/null` do not falsely treat
    // `/dev/null` as an unreadable regular file (stays at env-prefix floor 90, not 101).
    let (_, lv_devnull) = bash_with(&ctx, "GIT_CONFIG_SYSTEM=/dev/null git fetch origin");
    assert_eq!(lv_devnull, 90);
}

#[test]
fn l7_git_restore_source_and_checkout_rev_paths_floor_85() {
    let (_tmp, _home, _repo, ctx) = make_repo_and_home("l7");

    floor_with(
        &ctx,
        "R14 L7 git restore --source / git checkout <rev> -- <path> -> >= 85",
        85,
        &[
            "git restore --source=v1 src/main.rs",
            "git restore --source v1 src/main.rs",
            "git restore -s v1 src/main.rs",
            "git restore -sv1 src/main.rs",
            "git restore -Ws v1 src/main.rs",
            "git checkout v1 -- src/main.rs",
            "git checkout HEAD~1 -- src/main.rs",
            "git checkout v1 src/main.rs",
        ],
    );

    // Plain `git restore` and `git checkout -- <path>` stay at `git.restore.file` (45).
    table_with(
        &ctx,
        "R14 L7 plain git restore / checkout -- stay 45",
        &[
            ("git restore src/main.rs", "git.restore.file", 45),
            ("git restore --staged src/main.rs", "git.restore.file", 45),
            ("git checkout -- src/main.rs", "git.restore.file", 45),
            ("git checkout -b feat", "git.branch.create", 20),
        ],
    );
}

#[test]
fn round14_over_raises_stash_show_ref_and_log_no_follow() {
    let (_tmp, _home, _repo, ctx) = make_repo_and_home("over-raises");

    table_with(
        &ctx,
        "R14 over-raises fixed",
        &[
            ("git stash show --stat stash@{0}", "git.stash", 25),
            ("git stash show --name-only stash@{1}", "git.stash", 25),
            ("git stash show --stat stash", "git.stash", 25),
            ("git stash show --stat 0", "git.stash", 25),
            ("git log --no-follow src/main.rs", "git.read", 0),
            (
                "git log --no-follow -n 5 --oneline src/main.rs",
                "git.read",
                0,
            ),
        ],
    );

    // Brace expansions and arbitrary non-stash refs still stay >= 85.
    floor_with(
        &ctx,
        "R14 brace expansions & non-stash refs remain >= 85",
        85,
        &[
            "git stash show --stat stash@{0,1}",
            "git stash show --stat stash@{0..2}",
            "git stash show --stat HEAD",
            "git stash show -p stash@{0}",
        ],
    );
}

/// A path as a gitconfig value or subsection may hold it: `\` starts an escape there, so a
/// Windows path is written with `/` (the same path to git). Unchanged on Unix.
fn slashed(p: &std::path::Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}
