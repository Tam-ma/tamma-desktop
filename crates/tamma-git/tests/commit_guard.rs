//! The staged-secret guard (`git-commit-push`): the commit set, its fingerprint, the push range,
//! commit and push, against real system Git. Names only: no staged file is ever opened.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_git::hygiene::{
    commit_index, committed, head_commit, push, push_range, push_target, pushes_default_branch,
    staged, undo_commit, CheckOutcome,
};
use tamma_git::Git;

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
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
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
}

struct Fx {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    repo: PathBuf,
    git: Git,
}

impl Fx {
    fn new() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = base.join("repo");
        init(&repo);
        write(&repo, "README.md", "hello\n");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);
        Fx {
            _tmp: tmp,
            base,
            repo,
            git: Git::system().unwrap(),
        }
    }

    /// A bare `origin` with `main` pushed and tracked.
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
fn before_the_first_commit_everything_staged_is_checked() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = std::fs::canonicalize(tmp.path()).unwrap().join("fresh");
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
    let new = commit_index(&fx.git, &fx.repo, "Add the library\n\nBody.").unwrap();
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
    assert!(staged(&fx.git, &fx.repo).unwrap().is_empty());

    undo_commit(&fx.git, &fx.repo, &new, Some(&before)).unwrap();
    assert_eq!(head_commit(&fx.git, &fx.repo).unwrap().unwrap(), before);
    assert_eq!(
        staged(&fx.git, &fx.repo).unwrap().fingerprint(),
        fp,
        "the staged files stay staged"
    );
    // A HEAD that moved on is never taken back.
    assert!(undo_commit(&fx.git, &fx.repo, &new, Some(&before)).is_err());
}

#[test]
fn the_push_range_covers_every_commit_the_remote_lacks() {
    let fx = Fx::new().with_remote();
    let target = push_target(&fx.git, &fx.repo).unwrap();
    assert_eq!(
        (target.remote.as_str(), target.dest.as_str()),
        ("origin", "refs/heads/main")
    );
    assert!(push_range(&fx.git, &fx.repo, &target).unwrap().is_empty());
    assert!(pushes_default_branch(&fx.git, &fx.repo, &target).unwrap());

    // A secret committed and then deleted is still in the pushed history.
    write(&fx.repo, ".env", "x");
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "oops"]);
    git(&fx.repo, &["rm", "-q", ".env"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "remove"]);
    let target = push_target(&fx.git, &fx.repo).unwrap();
    let (report, _) = push_range(&fx.git, &fx.repo, &target)
        .unwrap()
        .check(CheckOutcome::SecretTracked);
    assert_eq!(report.outcome, CheckOutcome::SecretTracked);

    // A feature branch with clean commits pushes; the range is then empty.
    git(
        &fx.repo,
        &["checkout", "-q", "-b", "feature", "origin/main"],
    );
    write(&fx.repo, "src/a.rs", "x");
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "a"]);
    let target = push_target(&fx.git, &fx.repo).unwrap();
    assert_eq!(target.dest, "refs/heads/feature");
    assert!(!pushes_default_branch(&fx.git, &fx.repo, &target).unwrap());
    let (report, _) = push_range(&fx.git, &fx.repo, &target)
        .unwrap()
        .check(CheckOutcome::SecretTracked);
    assert_eq!(report.outcome, CheckOutcome::Clean);
    push(&fx.git, &fx.repo, &target).unwrap();
    assert_eq!(
        git(
            &fx.base.join("remote.git"),
            &["rev-parse", "refs/heads/feature"]
        ),
        target.tip
    );
    let target = push_target(&fx.git, &fx.repo).unwrap();
    assert!(push_range(&fx.git, &fx.repo, &target).unwrap().is_empty());
}

#[test]
fn a_detached_head_or_no_remote_has_no_push_target() {
    let fx = Fx::new();
    assert!(push_target(&fx.git, &fx.repo).is_err(), "no remote");
    let fx = fx.with_remote();
    git(&fx.repo, &["checkout", "-q", "--detach"]);
    assert!(push_target(&fx.git, &fx.repo).is_err(), "detached");
}
