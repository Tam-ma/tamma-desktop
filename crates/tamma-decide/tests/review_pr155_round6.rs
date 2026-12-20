//! Round-6 structural fail-closed layer (A1–A5) and regression tests (B1–B9) for the action
//! levels v2 matcher.
#![allow(clippy::disallowed_types)]
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

#[path = "support/scaling.rs"]
mod scaling;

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
    let c = classify_fixture(
        shipped_matrix(),
        &ctx(),
        &ToolCall::Bash {
            command: cmd.into(),
        },
    );
    (c.action_id, c.level)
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
            "tamma-r6-{tag}-{}-{}",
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

#[test]
fn a1_and_b1_b2_shell_parser_lone_amp_ansi_c_quotes_and_unbalanced_syntax() {
    // B1: lone `&` splits background commands without breaking `&&`, `>&`, `&>`, `<&`, `|&`.
    floor(
        "B1 lone background & splits commands -> 101",
        101,
        &[
            "echo x & rm -rf ~",
            "true & rm -rf ~",
            "git status & rm -rf ~",
            "echo x &>/dev/null & rm -rf ~",
            "ls 2>&1 & rm -rf ~",
            "echo x |& cat & rm -rf ~",
        ],
    );
    // Benign uses of `&>`, `>&`, `&&`, `|&` stay low.
    table(
        "B1 benign redirections and && stay low",
        &[
            ("echo x &>/dev/null", "fs.read", 0),
            ("ls 2>&1", "fs.read", 0),
            // `|&` is `2>&1 |`: both parts are read, and nothing here writes.
            ("echo x |& cat", "fs.read", 0),
            ("echo a && echo b", "fs.read", 0),
        ],
    );

    // B2: ANSI-C `$'...'` handles `\'` escapes in both splitter and substitution scanner.
    floor(
        "B2 ANSI-C $'...' escapes -> 101",
        101,
        &[
            r"echo $'a\'' $(rm -rf ~)",
            r"git status $'\'' ; rm -rf ~",
            r"echo $'foo\\' ; rm -rf ~",
            r"echo $'a\'' && rm -rf ~",
            r"echo $'a\'' & rm -rf ~",
            r#"echo $"hello $(rm -rf ~)" "#,
            r#"echo $"a\"" ; rm -rf ~"#,
            "echo x >| ~/.zshrc",
            "{ echo a; rm -rf ~; }",
            "(echo a; rm -rf ~)",
        ],
    );
    // Round 7 A'1 floored `$'...'` at 85; dial-75 A5 decodes plain ANSI-C escapes to the word.
    table(
        "B2 ANSI-C string is its decoded word",
        &[(r"echo $'hello\nworld'", "fs.read", 0)],
    );

    // A1: Unbalanced quotes / brackets fail closed to `unknown` (101).
    table(
        "A1 unbalanced syntax is shell.invalid (101)",
        &[
            ("echo 'unterminated", "shell.invalid", 101),
            ("echo \"unterminated", "shell.invalid", 101),
            ("echo $'unterminated\\'", "shell.invalid", 101),
            ("echo $(ls", "shell.invalid", 101),
            ("(ls", "shell.invalid", 101),
            ("echo `ls", "shell.invalid", 101),
        ],
    );

    // Comments after `#` do not trigger false positives or hide earlier commands.
    table(
        "A1 comments after #",
        &[
            ("echo hi # 'unclosed quote in comment", "fs.read", 0),
            ("ls -la # & rm -rf ~", "fs.read", 0),
        ],
    );
}

#[test]
fn a2_and_b3_command_words_with_slash_require_trusted_system_bin() {
    // B3: Relative or untrusted absolute paths with `/` cannot take rules below 85.
    floor(
        "B3 untrusted command words with / -> >= 85",
        85,
        &[
            "./echo hi",
            "./ls",
            "src/ls",
            "bin/rg foo",
            "/tmp/ls",
            "./git status",
            "../bin/cat Cargo.toml",
            "/var/tmp/cargo test",
            "/bin/../tmp/ls",
            "env ./ls",
            "command ./ls",
            "time ./git status",
        ],
    );
    // Trusted system bin directories stay low.
    table(
        "A2 trusted system bin paths keep low level",
        &[
            ("/bin/ls -la", "fs.read", 0),
            ("/usr/bin/git status", "git.read", 0),
            ("/usr/local/bin/rg foo src", "fs.read", 0),
            ("/opt/homebrew/bin/rg --smart-case foo src", "fs.read", 0),
        ],
    );
    // Explicitly confirmed project command with `/` still works as configured.
    let custom_ctx = ctx().with_test_commands(vec![vec!["./scripts/test.sh".into()]]);
    let (id, lv) = bash_with(&custom_ctx, "./scripts/test.sh");
    assert_eq!(id, "test.run");
    assert_eq!(lv, 30);
}

#[test]
fn a3_option_allowlists_and_b4_printf_v_and_b6_git_abbreviations() {
    // B4: `printf -v NAME` assigns a shell variable (same check as env prefix).
    floor(
        "B4 printf -v variable assignment -> >= 85",
        85,
        &[
            r#"printf -v PATH %s "$PWD/bin"; ls"#,
            r#"/usr/bin/printf -v PATH %s "$PWD/bin"; ls"#,
            "printf -v GIT_PAGER %s ./evil; git log",
            "printf -vFOO bar",
        ],
    );
    // Plain printf stays low.
    table(
        "B4 plain printf stays low",
        &[("printf '%s\\n' hello", "fs.read", 0)],
    );

    // B6: Git long-option abbreviations fail option allowlist (>= 85) and extract embedded commands/secret reads.
    floor(
        "B6 git transport flag abbreviations -> >= 85",
        85,
        &[
            "git fetch --upload-pa=./x origin",
            "git fetch --upload-pac ./x origin",
            "git ls-remote --u=./x origin",
            "git pull --upload-p=./x",
            "git fetch --upload-pa=./x",
        ],
    );
    floor(
        "B6 git transport flag abbreviation with destructive payload -> 101",
        101,
        &[
            "git fetch --upload-pa='rm -rf ~' origin",
            "git ls-remote --u='rm -rf ~' origin",
            "git pull --upload-p='rm -rf ~' origin",
        ],
    );
    floor(
        "B6 git commit/tag secret file abbreviations -> 101",
        101,
        &[
            "git commit --fil=~/.ssh/id_rsa",
            "git commit --templ=~/.ssh/id_rsa",
            "git tag -a v1 --fil=~/.ssh/id_rsa",
            "git commit --fil ~/.ssh/id_rsa",
            "git tag -a v1 --fil ~/.ssh/id_rsa",
        ],
    );

    // A3: Unknown/unlisted flags on commands below 85 floor at 85.
    floor(
        "A3 unlisted flags on low-level commands -> >= 85",
        85,
        &[
            "ls --unknown-flag",
            "rg --pre=evil foo src",
            "rg --p=evil foo src",
            "git status --bogus-flag",
            "git diff --ext-diff",
            "git log --bogus-flag",
            "cargo test --bogus-flag",
            "curl --config=/tmp/evil https://example.com",
        ],
    );

    // A3: Common benign flags remain at their expected low levels (no over-raises).
    table(
        "A3 common benign flags keep low levels",
        &[
            ("cargo test", "test.run", 30),
            ("cargo test --nocapture", "shell.run", 85),
            ("cargo test -- --nocapture", "shell.run", 85),
            ("rg --smart-case foo src", "fs.read", 0),
            ("rg --smart-case --hidden foo src", "shell.run", 85),
            ("git log --oneline --graph --decorate -n 20", "git.read", 0),
            ("ls -lahtr src", "fs.read", 0),
            ("git diff --stat --cached", "git.read", 0),
            ("git status --short --branch", "git.read", 0),
            ("git fetch --prune --tags origin", "git.fetch", 3),
            ("head -n 20 src/lib.rs", "fs.read", 0),
            ("tail -n 50 src/lib.rs", "fs.read", 0),
            ("wc -l src/lib.rs", "fs.read", 0),
            ("mkdir -p src/new_dir", "fs.write", 25),
            ("cp -r src/a.rs src/b.rs", "fs.write", 25),
            ("mv -f src/a.rs src/b.rs", "fs.write", 25),
            ("rm -rf src/tmp_dir", "fs.delete.untracked", 50),
            ("chmod +x src/script.sh", "shell.run", 85),
        ],
    );
}

#[test]
fn a4_and_b5_sed_script_allowlist_and_clustered_in_place() {
    // B5: sed write / read / exec / clustered -i cases.
    floor(
        "B5 sed write/read/exec to outside or shell -> 101",
        101,
        &[
            "sed -n 1w/home/dev/.zshrc src/x.rs",
            "sed -n '1{w /tmp/x\n}' src/x.rs",
            "sed -n 'r ~/.ssh/id_rsa' src/x.rs",
            "sed -n 'W /tmp/x' src/x.rs",
            "sed -ni 1p ~/.zshrc",
            "sed -Ein 's/a/b/' ~/.zshrc",
            "sed -sni 1p ~/.zshrc",
        ],
    );
    floor(
        "B5 sed exec with alternate delimiter or GNU step address -> >= 85",
        85,
        &[
            r"sed '\%x% e id' src/x.rs",
            "sed '1~2e id' src/x.rs",
            "sed 's/a/b/e' src/x.rs",
            "sed -n '1e rm -rf ~' src/x.rs",
        ],
    );
    // `sed` is deferred from the initial command map -> 85 (while all 101 raises above hold).
    table(
        "B5 sed deferred from initial map -> 85",
        &[
            ("sed -ni 1p src/x.rs", "shell.run", 85),
            ("sed -n 1p -- -i src/x.rs", "shell.run", 85),
            ("sed -n '1,20p' src/x.rs", "shell.run", 85),
            ("sed -E 's/foo/bar/g' src/x.rs", "shell.run", 85),
            ("sed -n '/^fn /p' src/x.rs", "shell.run", 85),
            ("sed -n '1~2p' src/x.rs", "shell.run", 85),
            ("sed -n '1{p;q}' src/x.rs", "shell.run", 85),
        ],
    );
}

#[cfg(unix)]
#[test]
fn a5_and_b7_b8_real_fs_globs_through_symlinks_and_chmod_rl_rh() {
    use std::os::unix::fs::symlink;

    let tmp = Tmp::new("globs-and-chmod");
    let home = tmp.p().join("home");
    let proj = tmp.p().join("proj");
    let run = proj.join("worktrees/run-1");
    let src_sub = run.join("src/sub");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::create_dir_all(&src_sub).unwrap();
    std::fs::write(home.join(".zshrc"), "# rc\n").unwrap();
    std::fs::write(home.join(".ssh/id_rsa"), "PRIVATE KEY\n").unwrap();
    std::fs::write(home.join("plain.txt"), "outside\n").unwrap();
    std::fs::write(run.join("src/a.txt"), "inside\n").unwrap();
    symlink(&home, src_sub.join("hl")).unwrap();

    let c = MatchContext::for_run(&run)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&proj)
        .with_home_dir(&home)
        .with_log_fallbacks(false);

    // B7: Globs traversing `src/sub/hl -> $HOME` for writes, deletes, and secret reads.
    for cmd in [
        "echo x >> src/*/hl/.zshrc",
        "sed -i 's/a/b/' src/*/hl/.zshrc",
        "cp src/a.txt src/*/hl/.zshrc",
        "tee -a src/*/hl/.zshrc",
        "rm -rf src/*/hl/*",
        "cat src/*/*/.ssh/*",
    ] {
        let (id, lv) = bash_with(&c, cmd);
        assert_eq!(lv, 101, "B7 expected 101 for `{cmd}`, got {id} ({lv})");
    }

    // B7: Read of outside non-secret file via glob -> 90 (`fs.read.outside`).
    let (id, lv) = bash_with(&c, "sed -n 1p src/*/hl/.zshrc");
    assert_eq!(
        lv, 90,
        "expected 90 for sed read through glob, got {id} ({lv})"
    );

    // In-run glob that only matches inside `run` stays low!
    let (id, lv) = bash_with(&c, "cat src/*.txt");
    assert_eq!(lv, 0, "in-run glob should stay 0, got {id} ({lv})");

    // B8: `chmod` / `chown` / `chgrp` with `-RL` and `-RH` walk nested symlinks and escalate >= 90.
    for cmd in [
        "chmod -RL 777 src",
        "chmod -RH 777 src",
        "chown -RL root src",
        "chgrp -RL staff src",
    ] {
        let (id, lv) = bash_with(&c, cmd);
        assert!(lv >= 90, "B8 expected >= 90 for `{cmd}`, got {id} ({lv})");
    }
    // Plain `chmod 644 src/a.txt` is deferred from the initial map -> 85 (while -RL/-RH stay >= 90).
    let (id, lv) = bash_with(&c, "chmod 644 src/a.txt");
    assert_eq!(id, "shell.run");
    assert_eq!(lv, 85);

    // `ls */*/*` matches `src/sub/hl` -> `$HOME`, escalating to 90 (`fs.read.outside`).
    let (id, lv) = bash_with(&c, "ls */*/*");
    assert_eq!(
        lv, 90,
        "ls */*/* hitting escaping symlink should be 90, got {id} ({lv})"
    );

    // A5: Over-budget glob bomb (`ls */*/*/...` through branching symlink loop) fails closed to 101 quickly.
    symlink(&run, src_sub.join("loop1")).unwrap();
    symlink(&run, src_sub.join("loop2")).unwrap();
    let bomb = format!("ls {}", vec!["*"; 20].join("/"));
    let ((id, lv), reads) = tamma_decide::matrix::measure_reads(|| bash_with(&c, &bomb));
    // Unbounded, the two loops double the directories at each of the 20 levels (about a
    // million listings). The shared path budgets (512 expanded paths, 2048 path evaluations)
    // stop it first; count the listings rather than time them, which a loaded runner cannot
    // change. It lists 385 today, and 1,152 with every budget tripled, so the bound sits just
    // above today's count: a looser one passes a budget raised several times over.
    assert!(
        reads.dirs_listed <= 400,
        "glob bomb listed {} directories; the path budget must stop it",
        reads.dirs_listed
    );
    assert_eq!(
        id, "shell.oversize",
        "over-budget glob bomb must fail closed to shell.oversize"
    );
    assert_eq!(lv, 101);
}

#[test]
fn b9_stdin_to_shell_pipe_and_over_raise_fixes() {
    // B9: Literal stdin-to-shell payloads classify their embedded payload.
    floor(
        "B9 echo/printf piped to shell interpreter -> 101",
        101,
        &[
            "echo rm -rf ~ | sh",
            "/bin/echo rm -rf ~ | /bin/sh",
            "printf 'rm -rf ~' | bash",
            "printf '%s\\n' 'rm -rf ~' | zsh",
        ],
    );

    // B9: Over-raise fixes (`sed` deferred -> 85).
    table(
        "B9 over-raise fixes",
        &[
            ("git -c core.fsmonitor=false status", "git.read", 0),
            ("git -c commit.gpgsign=false status", "git.read", 0),
            ("sed -n 1p -- -i src/x.rs", "shell.run", 85),
        ],
    );
    // `git config core.fsmonitor` and `git config get core.fsmonitor` (reads) do NOT over-raise to 90.
    for cmd in [
        "git config core.fsmonitor",
        "git config get core.fsmonitor",
        "git config --get core.fsmonitor",
    ] {
        let (id, lv) = bash(cmd);
        assert!(
            lv < 90,
            "read-only `{cmd}` should not over-raise to 90, got {id} ({lv})"
        );
    }
    // Writing `git config core.fsmonitor ./evil` still escalates to 90 (`fs.write.git_hooks`).
    floor(
        "git config write of dangerous key still escalates to 90",
        90,
        &[
            "git config core.fsmonitor ./evil",
            "git config set core.fsmonitor ./evil",
            "git -c core.fsmonitor=./evil status",
        ],
    );
}

#[test]
fn performance_stress_generators_finish_quickly() {
    // Each generator repeats a piece `n` times; the larger size is about the one this test has
    // always used. Growing `n` 8x must not cost much more than 8x: a wall-clock bound failed on
    // loaded runners, while the growth rate is the same on any machine.
    type Generator = fn(usize) -> String;
    let cases: [(&str, usize, Generator); 7] = [
        ("semis", 25, |n| vec!["echo a"; n].join("; ")),
        ("andand", 25, |n| vec!["echo a"; n].join(" && ")),
        ("amps", 25, |n| vec!["echo a"; n].join(" & ")),
        ("pipes", 12, |n| vec!["echo a"; n].join(" | ")),
        ("quotes", 50, |n| format!("echo {}", "'a'".repeat(n))),
        ("dollar", 25, |n| format!("echo {}", r"$'a\''".repeat(n))),
        ("sed", 25, |n| {
            format!("sed -n '{}' src/x.rs", "1p;".repeat(n))
        }),
    ];
    for (name, n, generate) in cases {
        scaling::assert_no_blowup(&format!("stress generator `{name}`"), n, |n| {
            let _ = bash(&generate(n));
        });
    }
}

#[test]
fn a_glob_over_a_big_directory_spends_the_path_evaluation_budget_only_on_matches() {
    // An entry the glob does not match is listed, not judged: it costs no path evaluation, so a
    // scratch folder full of earlier runs' folders does not make `big/z*` unreadable (roombook
    // v0.1.51). The listing itself has its own cap (65,536 entries; `roombook_v0151_classify.rs`
    // `a_glob_over_a_folder_past_the_listing_cap_is_oversize`). Entries it matches still spend
    // the 2,048-evaluation budget.
    let decide = |entries: usize, glob: &str| {
        let tmp = Tmp::new("eval-budget");
        let run = tmp.p().join("run");
        std::fs::create_dir_all(run.join("big")).unwrap();
        for i in 0..entries {
            std::fs::write(run.join(format!("big/f{i}")), "x").unwrap();
        }
        let c = MatchContext::for_run(&run)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_project_root(&run)
            .with_home_dir(tmp.p().join("home"))
            .with_log_fallbacks(false);
        bash_with(&c, &format!("cat {glob}"))
    };
    assert_eq!(decide(100, "big/z*"), ("fs.read".to_owned(), 0));
    assert_eq!(decide(3_000, "big/z*"), ("fs.read".to_owned(), 0));
    // Past the budget the command is `shell.oversize` (#584): always asks, named for the limit.
    assert_eq!(decide(3_000, "big/f*"), ("shell.oversize".to_owned(), 101));
}
