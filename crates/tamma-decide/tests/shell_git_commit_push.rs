//! Repo-hygiene PR 5: an agent's raw `git commit` / `git push` asks at 101 in every form git
//! can be reached by, and the escalations that were there keep their own actions.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/foreign_env.rs"]
mod foreign_env;

use std::path::{Path, PathBuf};

use tamma_decide::matrix::git_write::{GitWriteKind, GIT_COMMIT_SHELL, GIT_PUSH_SHELL};
use tamma_decide::matrix::{
    classify_call_with_map, shell_git_writes, shipped_matrix, ActionMatrix, Classification,
    CommandMap, InheritedEnv, LevelResolver, LevelSource, MatchContext, ShippedLevels, ToolCall,
};

struct Run {
    _tmp: tempfile::TempDir,
    worktree: PathBuf,
}

fn git_in(dir: &Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(ok.success(), "git {args:?}");
}

fn run() -> Run {
    let tmp = tempfile::tempdir().unwrap();
    let worktree = tamma_core::paths::canonicalize(tmp.path())
        .unwrap()
        .join("wt");
    std::fs::create_dir_all(worktree.join("app")).unwrap();
    git_in(&worktree, &["init", "-q", "-b", "feature"]);
    Run {
        _tmp: tmp,
        worktree,
    }
}

fn ctx(run: &Run) -> MatchContext {
    MatchContext::for_run(&run.worktree)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_cwd(&run.worktree)
}

fn classify(ctx: &MatchContext, map: &CommandMap, command: &str) -> Classification {
    classify_call_with_map(
        shipped_matrix(),
        ctx,
        &ToolCall::Bash {
            command: command.to_owned(),
        },
        map,
        &ShippedLevels,
    )
}

/// Both maps: the built-in one (dial 75) and the empty fail-closed one.
fn both(run: &Run, command: &str) -> [Classification; 2] {
    let c = ctx(run);
    [
        classify(&c, CommandMap::builtin_ref(), command),
        classify(&c, CommandMap::empty_ref(), command),
    ]
}

#[test]
fn every_commit_form_asks_at_101() {
    let run = run();
    for cmd in [
        "git commit -m 'fix'",
        "git commit -qm 'fix'",
        "git add -A && git commit -qm 'fix'",
        "git commit --amend --no-edit",
        "git commit -F msg.txt",
        "git -C app commit -m x",
        "git -c user.name=x commit -m x",
        "git --no-pager commit -m x",
        "env GIT_DIR=.git git commit -m x",
        "GIT_INDEX_FILE=/tmp/idx git commit -m x",
        "git -c alias.ci=commit ci -m x",
        "git commit-tree HEAD^{tree} -p HEAD -m x",
        "git update-ref refs/heads/feature abc123",
        "git commit-tree HEAD^{tree} -m x | xargs git update-ref refs/heads/feature",
        "git.exe -C app commit -m x",
        "GIT.EXE -C app commit -m x",
        "GIT-COMMIT.EXE -m x",
        "/usr/lib/git-core/git-commit-tree HEAD^{tree} -m x",
        "git-update-ref refs/heads/feature abc123",
        "git-stash create",
        "git --no-advice --no-lazy-fetch commit -m x",
        "git --attr-source HEAD commit -m x",
        "git --attr-source=HEAD commit -m x",
        "git --super-prefix dir/ commit -m x",
        "git notes add -m x",
        "git notes --ref=review append -m x",
        "git notes --ref review edit",
        "git notes copy one two",
        "bash -c -- 'git commit -m x'",
        "sh -c -e 'git commit -m x'",
        "bash -c - 'git commit -m x'",
        "sh -c - 'git commit -m x'",
        "env EXAMPLE=1 bash -c -- 'git commit -m x'",
        "env EXAMPLE=1 sh -c -e 'git commit -m x'",
        "git stash",
        "git stash -u",
        "git stash push -q -- app",
        "git stash save wip",
        "git stash create",
        "git stash store -m x abc123",
        "git rebase --continue",
        "git cherry-pick --continue",
        "git merge --continue",
        "git am 0001-fix.patch",
        "bash -c 'git commit -m x'",
        "sh -c \"git add . && git commit -m x\"",
        "cd app && git commit -m x",
        "/usr/bin/git commit -m x",
        "echo ok; git commit -m x",
    ] {
        for cls in both(&run, cmd) {
            assert_eq!(cls.level, 101, "{cmd}: {} {}", cls.action_id, cls.level);
        }
        let [built, _] = both(&run, cmd);
        assert!(
            [GIT_COMMIT_SHELL, "fs.write.outside", "fs.write.git_hooks"]
                .contains(&built.action_id.as_str())
                || built
                    .part_decisions
                    .iter()
                    .any(|p| p.action_id == GIT_COMMIT_SHELL),
            "{cmd}: {}",
            built.action_id
        );
    }
}

#[test]
fn plain_commit_names_the_shell_commit_action() {
    let run = run();
    for cmd in [
        "git commit -m 'fix'",
        "git add -A && git commit -qm 'fix'",
        "git -C app commit -m x",
        "git commit-tree HEAD^{tree} -m x",
        "git stash create",
        "git rebase --continue",
    ] {
        for cls in both(&run, cmd) {
            assert_eq!(cls.action_id, GIT_COMMIT_SHELL, "{cmd}");
        }
    }
}

#[test]
fn every_push_form_asks_at_101() {
    let run = run();
    for cmd in [
        "git push",
        "git push -u origin feature",
        "git push origin HEAD",
        "git push origin tamma/issue-42",
        "git push origin feature:refs/heads/feature",
        "git -C app push",
        "git push origin v1.0.0",
        "git push origin --tags",
        "GIT-PUSH.EXE origin feature",
        "git-send-pack origin feature",
        "git send-pack origin feature",
        "git commit -m x && git push",
        "bash -c 'git push'",
        "git push --mirror",
        "git push --all origin",
        "git push --dry-run origin feature",
        "git --git-dir=x push origin feature",
        "GIT_DIR=x git push origin feature",
        "git -C a -C b push",
        "git --no-pager push origin feature",
    ] {
        for cls in both(&run, cmd) {
            assert_eq!(cls.level, 101, "{cmd}: {} {}", cls.action_id, cls.level);
            assert!(
                cls.part_decisions.is_empty()
                    || cls
                        .part_decisions
                        .iter()
                        .any(|p| p.action_id == GIT_PUSH_SHELL),
                "{cmd}: {:?}",
                cls.part_decisions
            );
        }
    }
}

#[test]
fn the_older_escalations_keep_their_actions() {
    let run = run();
    for (cmd, want) in [
        ("git commit --no-verify -m x", "checks.skip.local"),
        ("git commit -nm x", "checks.skip.local"),
        ("HUSKY=0 git commit -m x", "checks.skip.local"),
        ("git push --no-verify", "checks.skip.local"),
        ("git push --force origin feature", "git.push.force.shared"),
        ("git push -f", "git.push.force.shared"),
        ("GIT-PUSH.EXE -f", "git.push.force.shared"),
        ("git push origin +feature", "git.push.force.shared"),
        (
            "git push --force-with-lease origin feature",
            "git.push.force.shared",
        ),
        ("git push origin --delete old", "git.branch.delete.remote"),
    ] {
        for cls in both(&run, cmd) {
            assert_eq!((cls.action_id.as_str(), cls.level), (want, 101), "{cmd}");
        }
    }
    // A push to the default branch was `git.push.default` (97); the shell push asks above it.
    let c = ctx(&run).with_fact("branch.is_default", "true");
    let cls = classify(&c, CommandMap::builtin_ref(), "git push origin main");
    assert_eq!((cls.action_id.as_str(), cls.level), (GIT_PUSH_SHELL, 101));
}

#[test]
fn other_git_work_is_unchanged() {
    let run = run();
    for cmd in [
        "git status",
        "git diff",
        "git log --oneline -5",
        "git add -A",
        "git stash list",
        "git stash pop -q",
    ] {
        let [built, _] = both(&run, cmd);
        assert!(
            built.action_id != GIT_COMMIT_SHELL && built.action_id != GIT_PUSH_SHELL,
            "{cmd}: {}",
            built.action_id
        );
        assert!(built.level < 101, "{cmd}: {}", built.level);
    }
}

fn writes(cwd: &Path, cmd: &str) -> Vec<(GitWriteKind, Option<PathBuf>, bool)> {
    shell_git_writes(cmd, cwd, &InheritedEnv::empty_known())
        .unwrap()
        .into_iter()
        .map(|w| (w.kind, w.dir, w.after_other_work))
        .collect()
}

#[test]
fn the_approval_check_finds_each_write_and_its_folder() {
    let wt = Path::new("/home/dev/run/wt");
    let here = Some(wt.to_path_buf());
    let app = Some(wt.join("app"));
    use GitWriteKind::*;
    for (cmd, want) in [
        ("git status && git diff", vec![]),
        (
            "pwd && cd app && git status && git commit -m draft",
            vec![(Commit, app.clone(), false)],
        ),
        (
            "xargs -I {} printf %s {} && git commit -m draft",
            vec![(Commit, here.clone(), true)],
        ),
        ("git commit -m x", vec![(Commit, here.clone(), false)]),
        ("git -C app commit -m x", vec![(Commit, app.clone(), false)]),
        (
            "cd app && git commit -m x",
            vec![(Commit, app.clone(), false)],
        ),
        (
            "env -C app git commit -m x",
            vec![(Commit, app.clone(), false)],
        ),
        (
            "bash -c 'cd app && git commit -m x'",
            vec![(Commit, None, false)],
        ),
        (
            "git add -A && git commit -m x && git push",
            vec![(Commit, here.clone(), false), (Push, here.clone(), true)],
        ),
        (
            "GIT_DIR=/tmp/x git commit -m x",
            vec![(Commit, None, false)],
        ),
        (
            "git --git-dir=/tmp/x commit -m x",
            vec![(Commit, None, false)],
        ),
        (
            "git --work-tree=/tmp commit -m x",
            vec![(Commit, None, false)],
        ),
        (
            "git -c alias.ci=commit ci -m x",
            vec![(CommitPlumbing, None, false)],
        ),
        ("cd \"$D\" && git commit -m x", vec![(Commit, None, false)]),
        (
            "git commit-tree t -m x",
            vec![(CommitPlumbing, here.clone(), false)],
        ),
        ("git push origin $BRANCH", vec![(Push, None, false)]),
        // A part before the commit or push that the check can't see through.
        (
            "npm test && git add -A && git commit -m x",
            vec![(Commit, here.clone(), true)],
        ),
        (
            "echo x > .env && git add -A && git commit -m x",
            vec![(Commit, here.clone(), true)],
        ),
        (
            "git cherry-pick abc && git push",
            vec![(Push, here.clone(), true)],
        ),
        (
            "echo done; git commit -m x",
            vec![(Commit, here.clone(), false)],
        ),
        // An alias from git config, or an add-on.
        ("git ci -m x", vec![(Alias, here.clone(), false)]),
        (
            "git config alias.ci commit && git ci -m x",
            vec![(Alias, here.clone(), true)],
        ),
        ("git lfs pull", vec![(Alias, here.clone(), false)]),
    ] {
        assert_eq!(writes(wt, cmd), want, "{cmd}");
    }
}

/// A person who lowers the shell push still meets `git.push.default` (97) on the default branch.
#[derive(Debug)]
struct LowShellPush;

impl LevelResolver for LowShellPush {
    fn effective_level(&self, matrix: &ActionMatrix, id: &str) -> Option<(u8, LevelSource)> {
        if id == GIT_PUSH_SHELL {
            return Some((60, LevelSource::Override));
        }
        ShippedLevels.effective_level(matrix, id)
    }
}

#[test]
fn the_default_branch_escalation_still_holds_under_a_lowered_shell_push() {
    let run = run();
    let c = ctx(&run).with_fact("branch.is_default", "true");
    let cls = classify_call_with_map(
        shipped_matrix(),
        &c,
        &ToolCall::Bash {
            command: "git push origin main".into(),
        },
        CommandMap::builtin_ref(),
        &LowShellPush,
    );
    assert_eq!(
        (cls.action_id.as_str(), cls.level),
        ("git.push.default", 97)
    );
}

/// An account may lower `git.push.shell`, but not the floor under a push that writes outside the
/// project: a push to a configured remote that is a folder outside, or one whose remotes can't
/// be known (set by an earlier part, a gitfile git refuses, or `GIT_DIR` from a sourced file in
/// a folder with no repo), stays a write outside. Control: a push to a network remote takes
/// the lowered level.
#[test]
fn a_lowered_shell_push_keeps_the_outside_floor() {
    let run = run();
    let wt = &run.worktree;
    // In Tamma's spelling, as the worktree is: a `cd` to a Windows short name (`RUNNER~1`) is an
    // unknown folder, which would be 101 by itself.
    let base = wt.parent().unwrap();
    let outside = base.join("outside-remote");
    let scratch = base.join("scratch");
    let plain = scratch.join("plain");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&plain).unwrap();
    for args in [
        &["remote", "add", "origin", outside.to_str().unwrap()][..],
        &["remote", "add", "net", "https://example.com/net.git"][..],
    ] {
        git_in(wt, args);
    }
    std::fs::write(wt.join("bad.git"), "not a gitfile\n").unwrap();
    let g = wt.join(".git");
    std::fs::write(
        wt.join("env.sh"),
        format!("export GIT_DIR='{}'\n", g.display()),
    )
    .unwrap();
    let c = ctx(&run).with_scratch_root(&scratch);
    let level = |command: &str| {
        let cls = classify_call_with_map(
            shipped_matrix(),
            &c,
            &ToolCall::Bash {
                command: command.into(),
            },
            CommandMap::builtin_ref(),
            &LowShellPush,
        );
        (cls.action_id, cls.level)
    };
    let (id, lv) = level("git push net feature");
    assert!(lv < 101, "control: a network remote: {id} ({lv})");
    let p = plain.display();
    for cmd in [
        "git push origin feature".to_owned(),
        "git -C app push origin feature".to_owned(),
        "export GIT_DIR=x; git push net feature".to_owned(),
        "git --git-dir=bad.git push net feature".to_owned(),
        format!("source ./env.sh && cd '{p}' && git push origin feature"),
    ] {
        let (id, lv) = level(&cmd);
        assert!(lv >= 101, "`{cmd}`: got {id} ({lv})");
    }
}

fn low_push_level(c: &MatchContext, command: &str) -> (String, u8) {
    let cls = classify_call_with_map(
        shipped_matrix(),
        c,
        &ToolCall::Bash {
            command: command.into(),
        },
        CommandMap::builtin_ref(),
        &LowShellPush,
    );
    (cls.action_id, cls.level)
}

/// A push remote that is no configured name is a path git writes to. Under an account that
/// lowers `git.push.shell`, a path outside the project, written as such or through a link in
/// the run, is still a write outside. Control: a folder in the run takes the lowered level.
#[test]
fn a_lowered_shell_push_to_a_path_outside_is_a_write_outside() {
    let run = run();
    std::fs::create_dir_all(run._tmp.path().join("outside-remote")).unwrap();
    let c = ctx(&run);
    let (id, lv) = low_push_level(&c, "git push app feature");
    assert!(lv < 101, "control: a folder in the run: {id} ({lv})");
    let mut cmds = vec![
        "git push ../outside-remote feature",
        "git push --repo ../outside-remote",
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../outside-remote", run.worktree.join("lnk")).unwrap();
        cmds.push("git push lnk feature");
    }
    for cmd in cmds {
        let (id, lv) = low_push_level(&c, cmd);
        assert!(lv >= 101, "`{cmd}`: got {id} ({lv})");
    }
}

/// With no run folder on disk (none named, or one that isn't there) a push's remotes can't be
/// read: under a lowered `git.push.shell` it keeps the outside floor.
#[test]
fn a_lowered_shell_push_with_no_run_folder_keeps_the_floor() {
    for (label, c) in [
        (
            "no run folder",
            MatchContext::default()
                .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known()),
        ),
        (
            "a missing run folder",
            MatchContext::for_run("/tamma-test-missing/run")
                .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known()),
        ),
    ] {
        let (id, lv) = low_push_level(&c, "git push net feature");
        assert!(lv >= 101, "{label}: got {id} ({lv})");
    }
}

/// git reads a push remote that is a path from the folder it runs in, which a work tree doesn't
/// move. At the run root (no folder in the context), `up` is a link in the run to a folder
/// outside; in the work tree's own repo `up` is a network remote, which must not vouch for it.
/// Control: run from that repo, `up` is the network remote.
#[cfg(unix)]
#[test]
fn a_lowered_shell_push_reads_a_path_from_where_git_runs() {
    let run = run();
    let wt = &run.worktree;
    std::fs::create_dir_all(run._tmp.path().join("outside-remote")).unwrap();
    std::os::unix::fs::symlink("../outside-remote", wt.join("up")).unwrap();
    let lib = wt.join("vendor/lib");
    std::fs::create_dir_all(&lib).unwrap();
    for args in [
        &["init", "-q"][..],
        &["remote", "add", "up", "https://example.com/up.git"][..],
    ] {
        git_in(&lib, args);
    }
    let mut c = ctx(&run);
    let (id, lv) = low_push_level(&c, "cd vendor/lib && git push up feature");
    assert!(lv < 101, "control: the network remote: {id} ({lv})");
    c.cwd = None;
    for cmd in [
        "git --work-tree=vendor/lib push up feature",
        "git -c core.worktree=vendor/lib push up feature",
    ] {
        let (id, lv) = low_push_level(&c, cmd);
        assert!(lv >= 101, "`{cmd}`: got {id} ({lv})");
    }
}

/// A push through a repo Tamma can't know: a git dir it can't place (`GIT_DIR=$X`,
/// `GIT_COMMON_DIR=$X`), one outside the project (here a repo whose `origin` has the run's own
/// URL), or an earlier `export GIT_DIR`. Under an account that lowers `git.push.shell`, the
/// remotes-unknown floor keeps each at 101; the plain push takes the lowered path (control).
/// At shipped levels every form is 101 by itself, the same for a push from a nested checkout
/// (a subshell, `cd` or `-C`). Whether such a push is the run's own branch is a fact no shell
/// push's level shows (`git.push` matches only Tamma's own push), so the unit tests in
/// `matcher_operands.rs` check it.
#[test]
fn a_push_through_a_repo_that_cant_be_known_keeps_the_floor() {
    let run = run();
    let wt = &run.worktree;
    git_in(
        wt,
        &["remote", "add", "origin", "https://example.com/run.git"],
    );
    let lib = wt.join("vendor/lib");
    let outside = run._tmp.path().join("outside");
    for (dir, url) in [
        (&lib, "https://example.com/lib.git"),
        (&outside, "https://example.com/run.git"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
        git_in(dir, &["init", "-q"]);
        git_in(dir, &["remote", "add", "origin", url]);
    }
    let c = ctx(&run);
    let (id, lv) = low_push_level(&c, "git push origin tamma/x");
    assert!(lv < 101, "control: the run's own remote: {id} ({lv})");
    let o = tamma_core::paths::canonicalize(&outside)
        .unwrap()
        .join(".git")
        .display()
        .to_string()
        .replace('\\', "/");
    let unknown = [
        "GIT_DIR=$X git push origin tamma/x".to_owned(),
        "GIT_COMMON_DIR=$X git push origin tamma/x".to_owned(),
        format!("GIT_DIR='{o}' git push origin tamma/x"),
        format!("git --git-dir='{o}' push origin tamma/x"),
        "export GIT_DIR=.git && git push origin tamma/x".to_owned(),
        "export GIT_DIR=$X && git push origin tamma/x".to_owned(),
    ];
    for cmd in &unknown {
        let (id, lv) = low_push_level(&c, cmd);
        assert!(lv >= 101, "`{cmd}` lowered: {id} ({lv})");
    }
    let nested = [
        "(cd vendor/lib; git push origin tamma/x)",
        "(cd vendor/lib && git push origin tamma/x)",
        "cd vendor/lib && git push origin tamma/x",
        "git -C vendor/lib push origin tamma/x",
    ];
    for cmd in unknown.iter().map(String::as_str).chain(nested) {
        for cls in both(&run, cmd) {
            assert!(
                cls.level >= 101,
                "`{cmd}`: {} ({})",
                cls.action_id,
                cls.level
            );
        }
    }
}

/// Every other test here reads the same with every single-letter name set in this process's
/// environment, as a CI job's `env:` may set `T`.
#[test]
fn the_tests_read_the_same_with_short_names_set() {
    foreign_env::rerun_with_short_names_set("the_tests_read_the_same_with_short_names_set");
}
