//! Round-5 security regression tests, performance stress test, nested link-following tree walks,
//! macOS symlink-root robustness, and low-risk baseline carve-outs for the action levels v2 matcher.
#![allow(clippy::disallowed_types)]
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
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
            "tamma-r5-{tag}-{}-{}",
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
fn high1_git_exec_path_escalates_while_bare_exec_path_stays_low() {
    floor(
        "git --exec-path=<dir> and --exec-path <dir> -> 90",
        90,
        &[
            "git --exec-path=./bin commit -m x",
            "git --exec-path=./bin fetch",
            "git --exec-path=./bin pull",
            "git --exec-path=./bin status",
            "git --exec-path ./bin status",
        ],
    );
    table(
        "bare git --exec-path (deferred from initial map -> 85)",
        &[("git --exec-path", "shell.run", 85)],
    );
}

#[test]
fn high2_git_config_allowlist_for_dash_c_and_git_config_writes() {
    floor(
        "non-allowlisted -c keys escalate to >= 90",
        90,
        &[
            "git -c gpg.program=./x commit -S -m msg",
            "git -c diff.x.textconv=./x diff",
            "git -c remote.o.uploadpack=./x fetch o",
            "git -c core.sshCommand=./x fetch",
            "git -c unknown.key=val status",
            "git -c core.worktree=~ status",
            "git config gpg.program ./x",
            "git config diff.x.textconv ./x",
            "git config remote.o.uploadpack ./x",
        ],
    );
    table(
        "core.worktree=~ with mutating git command -> 101",
        &[(
            "git -c core.worktree=~ checkout -- .",
            "fs.write.outside",
            101,
        )],
    );
    table(
        "allowlisted -c keys stay at their action's level",
        &[
            ("git -c user.name=bot status", "git.read", 0),
            ("git -c color.ui=always diff", "git.read", 0),
            ("git -c core.quotepath=false status", "git.read", 0),
            ("git -c advice.detachedHead=false log", "git.read", 0),
            (
                "git -c user.email=a@b.c commit -m msg",
                "git.commit.shell",
                101,
            ),
            ("git config user.email a@b.c", "git.config.local", 85),
        ],
    );
}

#[test]
fn high3_git_transport_exec_flags_across_subcommands() {
    floor(
        "transport --upload-pack / -u / --exec / --receive-pack floor at 85",
        85,
        &[
            "git ls-remote --upload-pack=./x o",
            "git ls-remote -u ./x o",
            "git archive --remote=r --exec=./x HEAD",
            "git fetch --upload-pack=./x origin",
            "git pull --upload-pack=./x origin main",
            "git clone --upload-pack=./x repo dst",
            "git push --receive-pack=./x origin feat",
        ],
    );
    floor(
        "transport flags running rm -rf ~ hit 101",
        101,
        &[
            "git ls-remote --upload-pack='rm -rf ~' o",
            "git archive --remote=r --exec='rm -rf ~' HEAD",
        ],
    );
    table(
        "non-upload-pack -u flags stay unaffected",
        &[
            ("git status -u", "git.read", 0),
            ("git add -u", "shell.run", 85),
            ("git push -u origin tamma/fix-1", "git.push.shell", 101),
        ],
    );
}

#[test]
fn medium1_brace_bomb_through_deep_symlink_chain_finishes_fast_and_returns_101() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let t = Tmp::new("deep-chain");
        let run = t.p().join("run");
        std::fs::create_dir_all(run.join("d")).expect("mkdir run/d");

        // Build a 60-deep symlink chain inside `run`: c0 -> d, c1 -> c0, ..., c59 -> c58.
        symlink(run.join("d"), run.join("c0")).expect("symlink c0");
        for i in 1..60 {
            symlink(run.join(format!("c{}", i - 1)), run.join(format!("c{i}")))
                .expect("symlink chain");
        }
        let real = MatchContext::for_run(&run)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_project_root(&run)
            .with_home_dir("/home/dev")
            .with_log_fallbacks(false);
        let brace_command = |chain_link: &str, operands: usize| {
            let mut cmd = String::from("rm -rf");
            for _ in 0..operands {
                cmd.push_str(&format!(
                    " {chain_link}/{{a,b}}{{c,d}}{{e,f}}{{g,h}}{{i,j}}"
                ));
            }
            cmd
        };
        let brace_bomb = |chain_link: &str, operands: usize| {
            let command = brace_command(chain_link, operands);
            classify_fixture(shipped_matrix(), &real, &ToolCall::Bash { command })
        };

        // 150 operands x 32 brace expansions (~4.5 KB command, 4,800 expanded paths) stay under
        // the byte cap, and the expanded-path budget (512) makes them fail closed.
        let cmd = brace_command("c59", 150);
        assert!(
            cmd.len() < 16_000,
            "test command ({} bytes) must stay under byte cap",
            cmd.len()
        );
        let cl = brace_bomb("c59", 150);
        assert_eq!(
            (cl.action_id.as_str(), cl.level),
            ("shell.oversize", 101),
            "over expanded-path budget must fail closed to shell.oversize (101)"
        );
        // The level above is what shows the budget fired: an unbounded expansion would still
        // grow only linearly with the operands, so no timing check could tell. This one catches
        // superlinear work on the way, like re-expanding earlier operands: 8x the operands must
        // not cost much more than 8x. A 1 s bound failed at 1.3 s on a loaded runner; the growth
        // rate is the same on any machine.
        scaling::assert_no_blowup("brace bomb through 60-deep chain", 20, |n| {
            brace_bomb("c59", n);
        });

        // A live 20-deep chain under the budget (10 x 32 = 320 paths) is decided, and its cost
        // grows with the operands, not faster.
        assert!(brace_bomb("c20", 10).level >= 50);
        scaling::assert_no_blowup("brace expansion through 20-deep chain", 1, |n| {
            brace_bomb("c20", n);
        });
    }
}

#[test]
fn medium3_symlinked_roots_like_macos_var_private_var_classify_accurately() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let t = Tmp::new("alias-root");
        let real_base = t.p().join("private");
        let real_run = real_base.join("run");
        let real_home = real_base.join("home");
        std::fs::create_dir_all(real_run.join("src")).expect("mkdir real_run/src");
        std::fs::create_dir_all(real_home.join(".ssh")).expect("mkdir real_home/.ssh");
        std::fs::write(real_run.join("src/a.rs"), "fn main() {}").expect("write a.rs");
        std::fs::write(real_home.join(".ssh/id_rsa"), "secret").expect("write id_rsa");
        std::fs::write(real_home.join(".zshrc"), "export X=1").expect("write zshrc");
        symlink(&real_home, real_run.join("link")).expect("symlink link -> real_home");

        // Simulate macOS `/var -> /private/var`: pass symlinked `alias_base/{run,home}` as roots.
        let alias_base = t.p().join("var_alias");
        symlink(&real_base, &alias_base).expect("symlink var_alias -> private");
        let alias_run = alias_base.join("run");
        let alias_home = alias_base.join("home");

        // Test BOTH builder construction AND direct struct-field assignment (no builder canonicalize).
        let mut raw_ctx = MatchContext::default()
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known());
        raw_ctx.run_root = Some(alias_run.clone());
        raw_ctx.project_root = Some(alias_run.clone());
        raw_ctx.cwd = Some(alias_run.clone());
        raw_ctx.home_dir = Some(alias_home.clone());
        raw_ctx.log_fallbacks = false;

        let builder_ctx = MatchContext::for_run(&alias_run)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_project_root(&alias_run)
            .with_home_dir(&alias_home)
            .with_log_fallbacks(false);

        for c in [&builder_ctx, &raw_ctx] {
            for (cmd, want_id, want_lv) in [
                ("rm -rf src", "fs.delete.untracked", 50),
                ("cat src/a.rs", "fs.read", 0),
                ("cp -r link/.ssh leak", "fs.read.secrets", 101),
                ("cp link/.zshrc x", "fs.read.outside", 90),
                ("echo x > link/.zshrc", "fs.write.outside", 101),
            ] {
                let cl = classify_fixture(
                    shipped_matrix(),
                    c,
                    &ToolCall::Bash {
                        command: cmd.into(),
                    },
                );
                assert_eq!(
                    (cl.action_id.as_str(), cl.level),
                    (want_id, want_lv),
                    "symlinked-root mismatch for `{cmd}`"
                );
            }
        }
    }
}

#[test]
fn medium2_recursive_link_following_commands_catch_nested_escaping_symlinks_and_cap_walks() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let t = Tmp::new("nested-links");
        let run = t.p().join("run");
        let home = t.p().join("home");
        std::fs::create_dir_all(run.join("src/sub")).expect("mkdir run/src/sub");
        std::fs::create_dir_all(home.join(".ssh")).expect("mkdir home/.ssh");
        std::fs::write(run.join("src/a.rs"), "fn main() {}").expect("write a.rs");
        std::fs::write(home.join(".zshrc"), "export X=1").expect("write zshrc");
        symlink(&home, run.join("src/sub/hl")).expect("symlink nested hl -> home");

        let real = MatchContext::for_run(&run)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_project_root(&run)
            .with_home_dir(&home)
            .with_log_fallbacks(false);

        for cmd in [
            "grep -R foo src",
            "rg -L foo src",
            "rg --follow foo src",
            "cp -rL src dst",
            "tar -h -czf out.tgz src",
            "tar -chzf out.tgz src",
            "rsync -aL src dst",
            "zip -r out.zip src",
        ] {
            let cl = classify_fixture(
                shipped_matrix(),
                &real,
                &ToolCall::Bash {
                    command: cmd.into(),
                },
            );
            assert!(
                cl.level >= 90,
                "link-following `{cmd}` missed nested escaping symlink: got {} ({})",
                cl.action_id,
                cl.level
            );
        }

        // Plain `grep -r` (no link following) and `zip -r -y` (store symlinks) stay low.
        let grep_r = classify_fixture(
            shipped_matrix(),
            &real,
            &ToolCall::Bash {
                command: "grep -r foo src".into(),
            },
        );
        assert_eq!((grep_r.action_id.as_str(), grep_r.level), ("fs.read", 0));

        let zip_y = classify_fixture(
            shipped_matrix(),
            &real,
            &ToolCall::Bash {
                command: "zip -r -y out.zip src".into(),
            },
        );
        assert_eq!((zip_y.action_id.as_str(), zip_y.level), ("shell.run", 85));

        // Nested symlink directly to `~/.ssh` escalates to `fs.read.secrets` (101).
        let run2 = t.p().join("run2");
        std::fs::create_dir_all(run2.join("src/sub")).expect("mkdir run2");
        symlink(home.join(".ssh"), run2.join("src/sub/keys")).expect("symlink keys -> .ssh");
        let real2 = MatchContext::for_run(&run2)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_project_root(&run2)
            .with_home_dir(&home)
            .with_log_fallbacks(false);
        let cl_sec = classify_fixture(
            shipped_matrix(),
            &real2,
            &ToolCall::Bash {
                command: "rg -L foo src".into(),
            },
        );
        assert_eq!(
            (cl_sec.action_id.as_str(), cl_sec.level),
            ("fs.read.secrets", 101)
        );

        // Tree over walk budget (> 512 entries) raises conservatively to 90.
        let run3 = t.p().join("run3");
        std::fs::create_dir_all(run3.join("big")).expect("mkdir big");
        for i in 0..550 {
            std::fs::write(run3.join(format!("big/f{i}.txt")), "x").expect("write file");
        }
        let real3 = MatchContext::for_run(&run3)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_project_root(&run3)
            .with_home_dir(&home)
            .with_log_fallbacks(false);
        let cl_big = classify_fixture(
            shipped_matrix(),
            &real3,
            &ToolCall::Bash {
                command: "grep -R foo big".into(),
            },
        );
        assert_eq!(
            (cl_big.action_id.as_str(), cl_big.level),
            ("fs.read.outside", 90)
        );
    }
}

#[test]
fn low_osascript_git_switch_echo_sed_and_quoted_heredocs() {
    floor(
        "osascript do shell script recurses",
        101,
        &[
            "osascript -e 'do shell script \"rm -rf ~\"'",
            "osascript -e 'do shell script \"cat ~/.ssh/id_rsa\"'",
        ],
    );
    floor(
        "plain git switch is checkout (85), not git.branch.create (20)",
        85,
        &["git switch main", "git switch existing-branch"],
    );
    table(
        "git switch -c / --create creates branch (20)",
        &[
            ("git switch -c fix/x", "git.branch.create", 20),
            ("git switch --create fix/x", "git.branch.create", 20),
        ],
    );
    floor(
        "git switch -C / --force-create resets a branch that may exist, like checkout -B (85)",
        85,
        &["git switch -C fix/x", "git switch --force-create fix/x"],
    );
    table(
        "echo, printf, true, :, read-only sed stay low; a heredoc is its command (dial-75 A5)",
        &[
            ("echo hi", "fs.read", 0),
            ("printf '%s\\n' hi", "fs.read", 0),
            ("echo x > /dev/null", "fs.read", 0),
            ("true", "fs.read", 0),
            (":", "fs.read", 0),
            // sed is intentionally omitted from the initial command map -> 85; outside still -> 90.
            ("sed -n 1p src/x.rs", "shell.run", 85),
            ("sed -n 1p ~/.zshrc", "fs.read.outside", 90),
            // A5: a quoted heredoc is data, so the part is the redirect's write in the folder.
            ("cat <<'EOF' > src/a.rs\nfn main() {}\nEOF", "fs.write", 25),
            (
                "cat > src/a.rs <<\"EOF\"\nfn main() {}\nEOF",
                "fs.write",
                25,
            ),
        ],
    );
    // Unquoted heredoc with substitution and interpreter heredoc MUST STILL escalate to 101!
    floor(
        "unquoted heredocs and interpreter heredocs still escalate",
        101,
        &[
            "cat <<EOF > src/a.rs\n$(rm -rf ~)\nEOF",
            "bash <<'EOF'\nrm -rf ~\nEOF",
            "cat <<'EOF' | sh\nrm -rf ~\nEOF",
            "cat <<'EOF' > ~/.zshrc\nexport X=1\nEOF",
        ],
    );
}
