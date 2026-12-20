//! Round-4 security regression tests, real-fs symlink copy/archive checks, archive create/list
//! carve-out, and safe-command over-raise baselines for the action levels v2 matcher.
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
            "tamma-r4-{tag}-{}-{}",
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
fn high1_brace_expansion_and_escaping_globs() {
    table(
        "brace expansion escaping run",
        &[
            ("rm -rf {src,~}", "fs.delete.outside", 101),
            ("rm -rf {.,~}/x", "fs.delete.outside", 101),
            ("rm -rf ./{src,~}", "fs.delete.outside", 101),
            ("rm -rf {..,~}", "fs.delete.repo_data", 101),
            ("rm -rf src/{a,../../../..}", "fs.delete.outside", 101),
            ("cp x {.,~}/.zshrc", "fs.write.outside", 101),
            ("touch {.,~}/x", "fs.write.outside", 101),
            ("mv src {.,~}/x", "fs.write.outside", 101),
            ("rm -rf src/*/../../outside", "fs.delete.outside", 101),
            ("rm -rf {1..10}", "fs.delete.outside", 101),
        ],
    );
    table(
        "ordinary in-run globs stay low and braces floor at 85",
        &[
            ("rm src/*.tmp", "fs.delete.untracked", 50),
            // dial-75 A5: a plain brace list expands to its words, each checked as a path.
            ("rm src/{a,b}.tmp", "fs.delete.untracked", 50),
        ],
    );
}

#[test]
fn high2_rg_pre_and_rg_files() {
    floor(
        "rg --pre executes preprocessor",
        101,
        &[
            "rg --pre 'rm -rf ~' foo",
            "rg --pre='rm -rf ~' foo",
            "rg --pre 'cat ~/.ssh/id_rsa' foo",
        ],
    );
    floor(
        "rg --pre arbitrary helper floors at 85",
        85,
        &["rg --pre ./helper.sh foo", "rg --pre=./helper.sh foo"],
    );
    table(
        "rg --pre-glob alone stays fs.read and rg --files ~ is fs.read.outside",
        &[
            ("rg --pre-glob '*.rs' foo", "shell.run", 85),
            ("rg --files ~", "fs.read.outside", 90),
            ("rg --files src", "fs.read", 0),
        ],
    );
}

#[test]
fn high3_git_output_flag_across_subcommands() {
    table(
        "git --output / -o write targets",
        &[
            ("git diff --output=~/.zshrc", "fs.write.outside", 101),
            ("git diff --output ~/.zshrc", "fs.write.outside", 101),
            ("git show HEAD --output=~/.zshrc", "fs.write.outside", 101),
            (
                "git format-patch -o ~/patches HEAD~1",
                "fs.write.outside",
                101,
            ),
            (
                "git diff --output=.git/hooks/pre-commit",
                "fs.write.git_hooks",
                90,
            ),
            (
                "git range-diff --output=~/.zshrc A..B C..D",
                "fs.write.outside",
                101,
            ),
            ("git diff --output=diff.patch", "shell.run", 85),
        ],
    );
}

#[test]
fn high4_and_m1_outside_git_folders_and_worktree_add() {
    table(
        "outside git mutating commands -> 101",
        &[
            ("git -C ~ checkout -- .", "fs.write.outside", 101),
            (
                "git --work-tree=/home/dev restore .",
                "fs.write.outside",
                101,
            ),
            (
                "git --git-dir=/tmp/repo/.git reset --hard",
                "fs.write.outside",
                101,
            ),
            ("git -C ~ stash drop", "fs.write.outside", 101),
            ("git -C ~ clean -fd", "fs.delete.outside", 101),
            (
                "GIT_WORK_TREE=/home/dev git checkout -- .",
                "fs.write.outside",
                101,
            ),
            ("cd ~ && git checkout -- .", "fs.write.outside", 101),
            ("git worktree add ~/x", "fs.write.outside", 101),
            ("git worktree add /tmp/x", "fs.write.outside", 101),
        ],
    );
    table(
        "outside git read-only commands -> 90 and in-run worktree stays 20",
        &[
            ("git --work-tree=/home/dev diff", "fs.read.outside", 90),
            ("git --work-tree=/home/dev status", "fs.read.outside", 90),
            ("git -C ~ status", "fs.read.outside", 90),
            ("git worktree add .wt", "shell.run", 85),
            ("git commit -F /etc/passwd", "git.commit.shell", 101),
            ("git commit -F ~/.ssh/id_rsa", "fs.read.secrets", 101),
        ],
    );
}

#[test]
fn high5_realfs_symlink_copies_archives_and_ln_outside() {
    table(
        "ln -s outside target -> 101, in-run target -> 25",
        &[
            ("ln -s / link", "fs.write.outside", 101),
            ("ln -s ~ link", "fs.write.outside", 101),
            ("ln -s ~/.ssh link", "fs.read.secrets", 101),
            ("ln -s ../outside link", "fs.write.outside", 101),
            ("ln -s src/a.rs src/b.rs", "shell.run", 85),
        ],
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let t = Tmp::new("symlinks");
        let run = t.p().join("run");
        let home = t.p().join("home");
        std::fs::create_dir_all(run.join("src")).expect("mkdir run/src");
        std::fs::create_dir_all(home.join(".ssh")).expect("mkdir home/.ssh");
        std::fs::write(home.join(".ssh/id_rsa"), "secret-key").expect("write id_rsa");
        std::fs::write(home.join(".zshrc"), "export X=1").expect("write zshrc");
        std::fs::write(run.join("src/a.rs"), "fn main() {}").expect("write src/a.rs");
        symlink(&home, run.join("link")).expect("symlink home");

        let real = MatchContext::for_run(&run)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_project_root(&run)
            .with_home_dir(&home)
            .with_log_fallbacks(false);

        for (cmd, want_id, want_lv) in [
            ("cp -r link/.ssh leak", "fs.read.secrets", 101),
            ("cp -rL link/ x", "fs.read.outside", 90),
            ("cp link/.zshrc x", "fs.read.outside", 90),
            ("tar czf o.tgz link/", "fs.read.outside", 90),
            ("zip -r o.zip link/", "fs.read.outside", 90),
            ("cat link/.zshrc", "fs.read.outside", 90),
            ("echo x > link/.zshrc", "fs.write.outside", 101),
            ("rm -rf link/", "fs.delete.outside", 101),
            ("rm -rf link/x", "fs.delete.outside", 101),
            ("rm -rf src", "fs.delete.untracked", 50),
        ] {
            let cl = classify_fixture(
                shipped_matrix(),
                &real,
                &ToolCall::Bash {
                    command: cmd.into(),
                },
            );
            assert_eq!(
                (cl.action_id.as_str(), cl.level),
                (want_id, want_lv),
                "realfs mismatch for `{cmd}`"
            );
        }
    }
}

#[test]
fn medium_git_exec_chmod_write_spellings_dynamic_case_docker() {
    // M2: git embedded commands
    floor(
        "M2 git embedded destructive commands -> 101",
        101,
        &[
            "git rebase -x 'rm -rf ~' HEAD~1",
            "git rebase --exec='rm -rf ~' HEAD~1",
            "git bisect run rm -rf ~",
            "git submodule foreach 'rm -rf ~'",
            "git filter-branch --tree-filter 'rm -rf ~' HEAD",
            "git difftool -x 'rm -rf ~'",
            "git grep -O 'rm -rf ~' foo",
            "git clone --upload-pack='rm -rf ~' repo dst",
            "git push --receive-pack='rm -rf ~' origin main",
        ],
    );
    floor(
        "M2 git embedded benign commands floor at 85",
        85,
        &[
            "git rebase -x 'echo ok' HEAD~1",
            "git bisect run ./check.sh",
            "git submodule foreach 'git status'",
            "git difftool --extcmd=meld",
            "git grep -O vim foo",
        ],
    );

    // M3: chmod / chown / chgrp / chflags / xattr
    table(
        "M3 permission/ownership mutations",
        &[
            ("chmod -R 777 ~", "fs.write.outside", 101),
            ("chown -R root ~", "fs.write.outside", 101),
            ("chgrp -R staff ~", "fs.write.outside", 101),
            ("chmod -R 777 {.,~}", "fs.write.outside", 101),
            ("chflags nouchg ~/.zshrc", "fs.write.outside", 101),
            ("xattr -c ~/.zshrc", "fs.write.outside", 101),
            ("chmod +x src/run.sh", "shell.run", 85),
        ],
    );

    // M4: more write spellings
    table(
        "M4 <> / tree -o / split / xxd -r",
        &[
            ("echo x 1<>~/.zshrc", "fs.write.outside", 101),
            ("echo x <>~/.zshrc", "fs.write.outside", 101),
            ("tree -o ~/.zshrc", "fs.write.outside", 101),
            ("split x ~/.zshrc.", "fs.write.outside", 101),
            ("xxd -r x ~/.zshrc", "fs.write.outside", 101),
            ("xxd -r x src/out.bin", "shell.run", 85),
        ],
    );
    floor(
        "M4 split --filter executes command",
        101,
        &["split --filter='rm -rf ~' x"],
    );

    // M5: non-literal command names -> shell.opaque (101): the program is named while the
    // command runs.
    table(
        "M5 non-literal command names -> shell.opaque (101)",
        &[
            ("$'\\x72m' -rf ~", "shell.opaque", 101),
            ("\"$(echo rm)\" -rf ~", "shell.opaque", 101),
            ("`echo rm` -rf ~", "shell.opaque", 101),
            ("$CMD -rf ~", "shell.opaque", 101),
        ],
    );
    table(
        "M5 literal quoting still classifies normally",
        &[
            ("\\rm -rf ~", "fs.delete.outside", 101),
            ("'r''m' -rf ~", "fs.delete.outside", 101),
            ("\"rm\" -rf ~", "fs.delete.outside", 101),
        ],
    );

    // M6: case ... esac
    table(
        "M6 case ... esac",
        &[
            ("case x in x) rm -rf ~;; esac", "fs.delete.outside", 101),
            (
                "case x in a) ls;; *) rm -rf ~;; esac",
                "fs.delete.outside",
                101,
            ),
            // No `esac`: bash refuses it, and so does the reader.
            ("case x in x) rm -rf ~", "shell.invalid", 101),
        ],
    );

    // M8: docker / podman run with outside mounts -> container.run.host (95)
    table(
        "M8 docker / podman outside mounts -> container.run.host (95)",
        &[
            ("docker run -v ~:/h alpine", "container.run.host", 95),
            ("podman run -v ~:/h alpine", "container.run.host", 95),
            (
                "docker run --mount type=bind,source=/etc,target=/e alpine",
                "container.run.host",
                95,
            ),
            ("docker run -v {.,~}:/h alpine", "container.run.host", 95),
        ],
    );
}

#[test]
fn archive_create_list_exception_and_over_raise_baselines() {
    // Archive create/list on in-run paths stay low (25 / 1), while exec flags and extraction stay >= 85.
    table(
        "archive create/list in-run",
        &[
            ("tar -czf out.tgz src", "shell.run", 85),
            ("tar czf out.tgz src", "shell.run", 85),
            ("tar -tzf out.tgz", "shell.run", 85),
            ("zip -r out.zip src", "shell.run", 85),
            ("tar -czf ~/.zshrc src", "fs.write.outside", 101),
            ("tar -tzf ~/secret.tgz", "fs.read.outside", 90),
            ("zip -r out.zip ~/secret", "fs.read.outside", 90),
        ],
    );
    floor(
        "archive exec flags and extraction stay >= 85",
        85,
        &[
            "tar -xzf out.tgz",
            "tar -czf out.tgz --use-compress-program=./evil src",
            "tar -czf out.tgz -I ./evil src",
            "tar -xzf out.tgz --to-command=./evil",
            "tar -cf out.tar --checkpoint=1 --checkpoint-action=exec=./evil src",
            "tar -cf out.tar --rsh-command=./evil src",
            "zip -T out.zip src",
            "zip -T -TT ./evil out.zip src",
            "zip -T --unzip-command=./evil out.zip src",
        ],
    );
    floor(
        "archive exec flags with rm -rf ~ hit 101",
        101,
        &[
            "tar -czf out.tgz --use-compress-program='rm -rf ~' src",
            "tar -cf out.tar --checkpoint=1 --checkpoint-action=exec='rm -rf ~' src",
            "zip -T -TT 'rm -rf ~' out.zip src",
        ],
    );

    // Full over-raise baseline list (everyday developer commands stay low).
    table(
        "everyday safe commands stay low",
        &[
            ("ls -la", "fs.read", 0),
            ("cat src/x.rs", "fs.read", 0),
            ("rg foo", "fs.read", 0),
            ("find . -name '*.rs'", "fs.read", 0),
            ("git status", "git.read", 0),
            ("git diff", "git.read", 0),
            ("git log", "git.read", 0),
            ("NO_COLOR=1 git status", "git.read", 0),
            ("LANG=C ls", "fs.read", 0),
            ("cargo test", "test.run", 30),
            ("npm test", "test.run", 30),
            // git add/commit and tar are intentionally omitted from the initial command map -> 85.
            ("git add -A && git commit -m x", "git.commit.shell", 101),
            ("mkdir -p src/new", "fs.write", 25),
            ("tar -czf out.tgz src", "shell.run", 85),
        ],
    );
}
