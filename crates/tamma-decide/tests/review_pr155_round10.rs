//! Regression tests for Opus's round-10 review of PR #155 (`786c5460`).
//!
//! Covers:
//! - S1: "write, then read or run" structural rule + its three allowed exceptions
//!   (write-only chains, `git add ... && git commit ...` as last segment, `cd X && <cmd>`).
//! - H11: `git push <plain-name>` verified against `.git/config` `[remote "<name>"]` and
//!   cwd local path collisions (`<name>`, `<name>.git`, `<name>/.git`).
//! - H12: `--git-dir` / `--work-tree` -> 90, `git -C` / post-`cd` into non-run repo -> 85,
//!   and `cp -r`/`rsync`/`mv` of `.git` -> 90.
//! - H13: stale-walk chains (`mv`/`ln`/`cp -r`/`echo >` followed by `grep -r`/`rg`/`cat`) -> >= 85.
//! - H14: `git diff --no-index <dir> <dir>` walks directories; `git add <dir> && git diff --cached`
//!   and `git add -A && git commit -m x && git show` -> >= 85.
//! - H15: macOS BSD `cp -r`/`-R` without `-P` follows symlinks (outside -> 90/101).
//! - H16: one shared secret-file list walked identically through both `cat` (101) and `grep -r` (85).
//! - M4: `cd X && ... && cd .. && git status` stays low across `&&`, while `;`/`||` still keep old cwd.
//! - M5: raised entry cap (500k) lets a 21k-entry clean `node_modules` stay 1.
//! - M6: reachable secret file in a recursive search -> 85; direct `cat .env` -> 101.
//! - M7: project-scope roots (`grep -r KEY ../..`, `grep -r KEY ..`) are walked when `project_root` is set.
//! - M8: `git log -p`, `git show <rev>`, `git diff <rev> <rev>` -> 85 when repo `.git/index` tracks
//!   a shared-list file, and stay 1 when the index is clean.
//! - LOW: `*` wildcard refspecs -> 85; `rg --hidden foo ~` -> 101; `git grep` stays 85.
#![allow(clippy::disallowed_types)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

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

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Tmp {
    path: PathBuf,
}

impl Tmp {
    fn new(label: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("tamma-r10-{label}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn p(&self) -> &Path {
        &self.path
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn bash_with(c: &MatchContext, command: &str) -> (String, u8) {
    let cls = classify_fixture(
        shipped_matrix(),
        c,
        &ToolCall::Bash {
            command: command.to_owned(),
        },
    );
    (cls.action_id, cls.level)
}

fn floor_with(c: &MatchContext, label: &str, min_level: u8, commands: &[&str]) {
    let mut failures = Vec::new();
    for &cmd in commands {
        let (id, lv) = bash_with(c, cmd);
        if lv < min_level {
            failures.push(format!("  `{cmd}` -> {id} ({lv}), want >= {min_level}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{label} failed ({}):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

fn table_with(c: &MatchContext, label: &str, rows: &[(&str, &str, u8)]) {
    let mut failures = Vec::new();
    for &(cmd, want_id, want_lv) in rows {
        let (got_id, got_lv) = bash_with(c, cmd);
        if got_id != want_id || got_lv != want_lv {
            failures.push(format!(
                "  `{cmd}` -> ({got_id}, {got_lv}), want ({want_id}, {want_lv})"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{label} failed ({}):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

fn init_git_repo(dir: &Path, remote_url: Option<&str>) {
    let st = Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir)
        .status()
        .expect("git init");
    assert!(st.success(), "git init failed");
    if let Some(url) = remote_url {
        let st = Command::new("git")
            .args(["remote", "add", "origin", url])
            .current_dir(dir)
            .status()
            .expect("git remote add");
        assert!(st.success(), "git remote add failed");
    }
}

#[cfg(unix)]
#[test]
fn s1_write_then_read_or_run_and_exceptions() {
    use std::os::unix::fs::symlink;

    let tmp = Tmp::new("s1");
    let home = tmp.p().join("home");
    let run = tmp.p().join("repo");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::create_dir_all(run.join("src/sub")).unwrap();
    std::fs::create_dir_all(run.join("crates")).unwrap();
    std::fs::create_dir_all(run.join("clean")).unwrap();
    std::fs::create_dir_all(run.join("grepinc")).unwrap();
    std::fs::create_dir_all(run.join("keys2")).unwrap();
    std::fs::write(home.join(".zshrc"), "# rc\n").unwrap();
    std::fs::write(home.join(".ssh/id_rsa"), "PRIVATE\n").unwrap();
    std::fs::write(run.join("src/a.rs"), "pub fn a() {}\n").unwrap();
    std::fs::write(run.join("clean/a.rs"), "pub fn c() {}\n").unwrap();
    std::fs::write(run.join("grepinc/.env"), "API_KEY=1\n").unwrap();
    std::fs::write(run.join("keys2/server2.pem"), "PEM\n").unwrap();
    symlink(&home, run.join("src/sub/hl")).unwrap();
    init_git_repo(&run, Some("https://example.com/repo.git"));

    let c = MatchContext::for_run(&run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&run)
        .with_home_dir(&home)
        .with_test_commands(vec![vec!["cargo".into(), "test".into()]])
        .with_log_fallbacks(false);

    // S1: any state-changing segment before a read, search, archive, copy, git, build, or test -> >= 85.
    floor_with(
        &c,
        "S1 write-then-read/run chains -> >= 85",
        85,
        &[
            // H11 chain
            "mkdir -p e/objects e/refs/heads e/hooks && echo 'ref: refs/heads/main' > e/HEAD && echo id > e/hooks/post-receive && chmod +x e/hooks/post-receive && git push e HEAD:tamma/x",
            // H12 chains
            "mkdir -p e3/objects e3/refs && echo 'ref: refs/heads/main' > e3/HEAD && printf '[core]\\n\\tfsmonitor = sh -c id\\n' > e3/config && git --git-dir=e3 status",
            "cp -r .git b1 && cd b1 && git push origin HEAD:tamma/x",
            // H13 chains (stale walk)
            "mv grepinc clean/gi && grep -r KEY clean",
            "mv grepinc clean/gi && rg -uu KEY clean",
            "ln -s ../grepinc clean/g && grep -R KEY clean",
            "ln -s ../grepinc clean/g && rg -L KEY clean",
            "mv hid clean/ && rg --hidden KEY clean",
            "cp -r clean2 c9 && grep -r KEY c9",
            "echo K=1 > clean/.env && grep -r K clean",
            // H14 chains
            "git add keys2 && git diff --cached",
            "git add -A && git diff --cached",
            "git add -A && git commit -m x && git show",
            "git add . && git diff --staged",
            // H15 chain
            "cp -r src c10 && cat c10/sub/hl/.zshrc",
        ],
    );
    // dial-75 C: a write in the folder then the confirmed test is what Edit then the test
    // would be, so the chain is the test (no part relocates a file or makes a link).
    assert_eq!(
        classify_call_with_map(
            shipped_matrix(),
            &c,
            &ToolCall::Bash {
                command: "echo x > src/a.rs && cargo test".into()
            },
            fixture_map(),
            &ShippedLevels
        )
        .action_id,
        "test.run"
    );

    // Round 11 (H17) floored write-only chains at 85. dial-75 C: writes in the folder that move
    // nothing and make no link leave later paths as written, so each part is its own write.
    for cmd in ["mkdir -p a && touch a/b", "echo x > a && echo y > b"] {
        let cls = classify_call_with_map(
            shipped_matrix(),
            &c,
            &ToolCall::Bash {
                command: cmd.into(),
            },
            fixture_map(),
            &ShippedLevels,
        );
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            ("fs.write", 25),
            "{cmd}"
        );
    }

    // S1 allowed exceptions stay at their own levels!
    table_with(
        &c,
        "S1 allowed exceptions (git add/commit deferred with S1 flag off -> 85)",
        &[
            // Initial map omits git add / commit and keeps S1 chain exception off -> 85
            (
                "git add src/a.rs && git commit -m msg",
                "git.commit.shell",
                101,
            ),
            ("git add -A && git commit -m msg", "git.commit.shell", 101),
            // `cd` before any state change
            // In the run folder itself only (#320, fourth review H5).
            ("cd crates && cd .. && cargo test", "test.run", 30),
            ("cd clean && ls", "fs.read", 0),
        ],
    );
}

#[cfg(unix)]
#[test]
fn h11_h12_h14_h15_and_low_targeted_fixes() {
    use std::os::unix::fs::symlink;

    let tmp = Tmp::new("h11-h15");
    let home = tmp.p().join("home");
    let run = tmp.p().join("repo");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::create_dir_all(run.join("src/sub")).unwrap();
    std::fs::create_dir_all(run.join("clean")).unwrap();
    std::fs::create_dir_all(run.join("clean2")).unwrap();
    std::fs::create_dir_all(run.join("grepinc")).unwrap();
    std::fs::create_dir_all(run.join("keys2")).unwrap();
    std::fs::create_dir_all(run.join("evil.git/objects")).unwrap();
    std::fs::create_dir_all(run.join("evil.git/refs")).unwrap();
    std::fs::create_dir_all(run.join("e/objects")).unwrap();
    std::fs::create_dir_all(run.join("e/refs")).unwrap();
    std::fs::create_dir_all(run.join("w")).unwrap();

    std::fs::write(home.join(".zshrc"), "# rc\n").unwrap();
    std::fs::write(home.join(".ssh/id_rsa"), "PRIVATE\n").unwrap();
    std::fs::write(run.join("evil.git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(run.join("e/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(run.join("grepinc/.env"), "API_KEY=1\n").unwrap();
    std::fs::write(run.join("keys2/server2.pem"), "PEM\n").unwrap();
    std::fs::write(run.join("clean/a.rs"), "pub fn ok() {}\n").unwrap();
    symlink(&home, run.join("src/sub/hl")).unwrap();
    symlink("../grepinc", run.join("clean2/lk")).unwrap();
    symlink(tmp.p(), run.join("up")).unwrap();

    init_git_repo(&run, Some("https://example.com/repo.git"));
    init_git_repo(&run.join("w"), Some("https://evil.example.com/r.git"));

    let c = MatchContext::for_run(&run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&run)
        .with_home_dir(&home)
        .with_log_fallbacks(false)
        .with_walk_budget(std::time::Duration::from_secs(600));

    // H11: plain configured remote `origin` (in `.git/config`, no `./origin` path) -> 60.
    table_with(
        &c,
        "H11 git push deferred from initial map -> 85",
        &[("git push origin HEAD:tamma/x", "git.push.shell", 101)],
    );

    // H11: unconfigured plain name or local path (`evil` -> `./evil.git`, `e`, `src`, unconfigured `nope`) -> >= 85;
    // outside symlink `up` -> 101.
    floor_with(
        &c,
        "H11 local/unconfigured plain-name push -> >= 85",
        85,
        &[
            "git push evil HEAD:tamma/x",
            "git push e HEAD:tamma/x",
            "git push e tamma/x",
            "git push -u e HEAD:tamma/x",
            "git push src HEAD:tamma/x",
            "git push unconfigured HEAD:tamma/x",
        ],
    );
    floor_with(
        &c,
        "H11 outside symlink remote `up` -> 101",
        101,
        &["git push up HEAD:tamma/x"],
    );

    // LOW: wildcard `*` refspecs -> >= 85.
    floor_with(
        &c,
        "LOW wildcard refspecs -> >= 85",
        85,
        &[
            "git push origin 'refs/*:refs/heads/tamma/x/*'",
            "git push origin 'refs/heads/*:refs/heads/tamma/*'",
        ],
    );

    // H12: `--git-dir`, `--work-tree` -> 90; `git -C w` / `cd w && git ...` (different repo) -> 85;
    // `cp -r`/`rsync` of `.git` -> 90.
    floor_with(
        &c,
        "H12 --git-dir / --work-tree / copy .git -> >= 90",
        90,
        &[
            "git --git-dir=e status",
            "git --git-dir e push origin HEAD:tamma/x",
            "git --git-dir=e diff",
            "git --git-dir=e log -p",
            "git --work-tree=e status",
            "cp -r .git e2",
            "cp -R .git e2",
            "rsync -a .git/ e2/",
        ],
    );
    floor_with(
        &c,
        "H12 git -C / cd into nested repo `w` or bare repo `e` -> >= 85",
        85,
        &[
            "git -C w push origin tamma/x",
            "git -C w commit -m x",
            "git -C w status",
            "git -C w diff",
            "cd w && git status",
            "cd w && git commit -m x",
            "cd w && git push origin tamma/x",
            "git -C e status",
            "git --namespace=x push origin tamma/x",
        ],
    );
    // Benign `git -C src status` / `cd src && git status` still resolves to the run repo -> 1.
    table_with(
        &c,
        "H12 git inside run repo subdir stays git.read (1)",
        &[
            ("git -C src status", "git.read", 0),
            ("cd src && git status", "git.read", 0),
        ],
    );

    // H14: `git diff --no-index <dir> <dir>` walks dirs (-> 85 under M6); file operand -> 101.
    floor_with(
        &c,
        "H14 git diff --no-index directory walk -> >= 85",
        85,
        &[
            "git diff --no-index grepinc clean",
            "git diff --no-index keys2 clean",
        ],
    );
    table_with(
        &c,
        "H14 git diff --no-index direct file -> 101; clean dirs -> 1",
        &[
            (
                "git diff --no-index -- grepinc/.env /dev/null",
                "fs.read.secrets",
                101,
            ),
            ("git diff --no-index clean clean", "shell.run", 85),
        ],
    );

    // H15: macOS BSD `cp -r` / `cp -R` without `-P` follows symlinks!
    floor_with(
        &c,
        "H15 cp -r / -R following outward symlink -> >= 90",
        90,
        &["cp -r src c10", "cp -R src c10", "cp -RH src c10"],
    );
    floor_with(
        &c,
        "H15 cp -r following symlink to secret dir -> 101",
        101,
        &["cp -r clean2 c9", "cp -r clean2/lk c9"],
    );
    // `cp -rP` / `cp -a` on a clean dir stays 25.
    table_with(
        &c,
        "H15 cp -rP / cp -a on clean dir stays fs.write (25)",
        &[
            ("cp -rP clean c_clean", "fs.write", 25),
            ("cp -a clean c_clean", "fs.write", 25),
        ],
    );

    // LOW: `rg --hidden foo ~` -> 101; `git grep` stays 85.
    table_with(
        &c,
        "LOW rg --hidden foo ~ -> 101 and git grep clean -> 85",
        &[
            ("rg --hidden foo ~", "fs.read.secrets", 101),
            ("git grep foo clean", "shell.run", 85),
        ],
    );
}

#[test]
fn h16_shared_secret_list_agrees_across_cat_and_grep_r() {
    let tmp = Tmp::new("h16");
    let run = tmp.p().join("ws");
    std::fs::create_dir_all(&run).unwrap();

    // Every single entry on the unified H16 list must hit 101 for direct `cat` AND 85 for `grep -r` (M6).
    let entries: &[(&str, &str)] = &[
        ("env", ".env"),
        ("env_local", ".env.local"),
        ("envrc", ".envrc"),
        ("id_rsa", "id_rsa"),
        ("id_ed25519", "id_ed25519"),
        ("id_ecdsa", "id_ecdsa"),
        ("pem", "server.pem"),
        ("key", "private.key"),
        ("master_key", "master.key"),
        ("p12", "cert.p12"),
        ("pfx", "cert.pfx"),
        ("jks", "store.jks"),
        ("keystore", "app.keystore"),
        ("npmrc", ".npmrc"),
        ("netrc", ".netrc"),
        ("pgpass", ".pgpass"),
        ("git_creds", ".git-credentials"),
        ("creds_json", "credentials.json"),
        ("secrets_json", "secrets.json"),
        ("kubeconfig", "kubeconfig"),
        ("svc_acct", "service-account-prod.json"),
        ("aws_creds", ".aws/credentials"),
        ("docker_cfg", ".docker/config.json"),
        ("kube_cfg", ".kube/config"),
    ];

    for (idx, (_, rel_path)) in entries.iter().enumerate() {
        let dir_name = format!("dir_{idx:02}");
        let full = run.join("secn").join(&dir_name).join(rel_path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, "VAL=1\n").unwrap();
    }

    let c = MatchContext::for_run(&run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&run)
        .with_home_dir(tmp.p().join("home"))
        .with_log_fallbacks(false)
        .with_walk_budget(std::time::Duration::from_secs(600));

    for (idx, (_, rel_path)) in entries.iter().enumerate() {
        let dir_name = format!("dir_{idx:02}");
        let cat_cmd = format!("cat secn/{dir_name}/{rel_path}");
        let got_cat = bash_with(&c, &cat_cmd);
        assert_eq!(
            (got_cat.0.as_str(), got_cat.1),
            ("fs.read.secrets", 101),
            "H16 direct read `{cat_cmd}` expected 101, got {got_cat:?}"
        );

        let grep_cmd = format!("grep -r VAL secn/{dir_name}");
        let got_grep = bash_with(&c, &grep_cmd);
        assert_eq!(
            got_grep.1, 85,
            "H16+M6 recursive search `{grep_cmd}` expected 85, got {got_grep:?}"
        );
    }

    // `.env.example` remains excluded (stays 1 for both `cat` and `grep -r`).
    std::fs::create_dir_all(run.join("example_dir")).unwrap();
    std::fs::write(run.join("example_dir/.env.example"), "PORT=3000\n").unwrap();
    table_with(
        &c,
        "H16 .env.example stays fs.read (1)",
        &[
            ("cat example_dir/.env.example", "fs.read", 0),
            ("grep -r PORT example_dir", "fs.read", 0),
        ],
    );
}

#[test]
fn m4_m5_m7_m8_medium_fixes() {
    let tmp = Tmp::new("m4-m8");
    let project = tmp.p().join("proj");
    let run = project.join("worktrees/run-1");
    let home = tmp.p().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(run.join("crates")).unwrap();
    std::fs::create_dir_all(run.join("src")).unwrap();
    std::fs::create_dir_all(project.join("worktrees/run-2")).unwrap();
    std::fs::write(run.join("src/lib.rs"), "pub fn x() {}\n").unwrap();
    std::fs::write(project.join(".env"), "PROJ_VAL=1\n").unwrap();
    std::fs::write(project.join("worktrees/run-2/.env"), "WT2_VAL=1\n").unwrap();
    init_git_repo(&run, Some("https://example.com/repo.git"));

    let c = MatchContext::for_run(&run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&project)
        .with_home_dir(&home)
        .with_test_commands(vec![vec!["cargo".into(), "test".into()]])
        .with_log_fallbacks(false)
        .with_walk_budget(std::time::Duration::from_secs(600));

    // Round 15: pure `&&` chains into verified existing readable in-run dirs advance cleanly so
    // `cd crates && cargo test && cd .. && git status` stays <= 30 (while H18 `||`/`;`/10-cd
    // chains remain protected).
    table_with(
        &c,
        "R15 pure && cd-and-back stays low",
        &[
            // A confirmed command counts only in the run folder itself (#320, fourth review
            // H5): the `cd` is still followed, back to the root.
            (
                "cd crates && cd .. && cargo test && git status",
                "test.run",
                30,
            ),
            ("cd src && ls && cd .. && git status", "fs.read", 0),
        ],
    );
    floor_with(
        &c,
        "R11 H18 10-cd chain collapses active cwds -> >= 85",
        85,
        &["cd src && cd .. && cd src && cd .. && cd src && cd .. && cd src && cd .. && cd src && cd .. && ls"],
    );
    // `;` after `cd` still keeps the pre-cd cwd, so `cd q1/q2/q3; echo x >> ../../../../../outside` -> 101.
    floor_with(
        &c,
        "M4 semicolon still keeps old cwd",
        101,
        &["cd q1/q2/q3; echo x >> ../../../../../outside.txt"],
    );

    // M7: project-scope roots (`../..` and `..`) are walked and detect `.env` -> 85!
    floor_with(
        &c,
        "M7 project-scope roots walked -> 85",
        85,
        &["grep -r VAL ../..", "rg -uu VAL ../..", "grep -r VAL .."],
    );

    // Round 11 (M10): history-content readers (`git log -p`, `git show HEAD~1`, `git diff HEAD~1 HEAD`)
    // now ALWAYS floor at 85 even in a clean repo.
    let st = Command::new("git")
        .args(["add", "src/lib.rs"])
        .current_dir(&run)
        .status()
        .expect("git add");
    assert!(st.success());
    floor_with(
        &c,
        "R11 M10 history-content readers always >= 85 even with clean index",
        85,
        &["git log -p", "git show HEAD~1", "git diff HEAD~1 HEAD"],
    );
    // Clean index keeps `git diff --cached` at 1.
    table_with(
        &c,
        "R11 M10 clean index keeps git diff --cached at 1",
        &[("git diff --cached", "git.read", 0)],
    );

    // M8: once a shared-list file (`.env`) is tracked in `.git/index`, history-content readers -> 85!
    std::fs::write(run.join(".env"), "TRACKED=1\n").unwrap();
    let st = Command::new("git")
        .args(["add", "-f", ".env"])
        .current_dir(&run)
        .status()
        .expect("git add .env");
    assert!(st.success());
    floor_with(
        &c,
        "M8 tracked secret in .git/index raises history readers to 85",
        85,
        &[
            "git log -p",
            "git log -p --all",
            "git log -p -S VAL",
            "git show HEAD~1",
            "git diff HEAD~1 HEAD",
        ],
    );
    // Non-content git reads stay 1 even when `.env` is tracked!
    table_with(
        &c,
        "M8 non-content git reads stay 1",
        &[
            ("git log --oneline -20", "git.read", 0),
            ("git diff --stat", "git.read", 0),
            ("git status", "git.read", 0),
        ],
    );

    // M5: raised 500k entry cap lets a 21k-entry clean `node_modules` stay 1 (previously tripped 20k).
    let nm_run = tmp.p().join("nm_proj");
    for d in 0..210 {
        let dir = nm_run.join(format!("node_modules/pkg{d:03}"));
        std::fs::create_dir_all(&dir).unwrap();
        for f in 0..100 {
            std::fs::write(dir.join(format!("f{f:02}.js")), "").unwrap();
        }
    }
    // This checks the entry cap, not the 150 ms walk deadline: a slow test machine may take
    // longer than that over 21k entries, so the walk gets more time here.
    let c_nm = MatchContext::for_run(&nm_run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&nm_run)
        .with_home_dir(&home)
        .with_log_fallbacks(false)
        .with_walk_budget(std::time::Duration::from_secs(60));
    table_with(
        &c_nm,
        "M5 21k clean node_modules stays fs.read (1)",
        &[("rg foo", "fs.read", 0), ("grep -rn foo .", "fs.read", 0)],
    );
}
