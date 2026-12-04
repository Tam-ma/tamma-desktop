//! Tamma's pre-commit hook end to end: a real `git commit` runs the installed hook, which runs
//! this crate's `tamma` binary. On Windows the hook runs through Git for Windows' `sh`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tamma_git::secret_hook::{
    install, HookRecord, InstallOutcome, ProjectHook, Store, UNAVAILABLE_WARNING,
};
use tamma_git::Git;

const TAMMA: &str = env!("CARGO_BIN_EXE_tamma");

fn git_cmd(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        // The hook must never need the daemon or a state root.
        .env("TAMMA_NO_BOOTSTRAP", "1");
    cmd
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_cmd(dir, args).output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn commit(dir: &Path, extra: &[&str]) -> Output {
    let mut args = vec!["commit", "-q", "-m", "change"];
    args.extend_from_slice(extra);
    git_cmd(dir, &args).output().unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

struct Fx {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    repo: PathBuf,
}

impl Fx {
    fn new() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let repo = base.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "core.hooksPath", ""]);
        git(&repo, &["config", "--unset", "core.hooksPath"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);
        Fx {
            _tmp: tmp,
            base,
            repo,
        }
    }

    fn install_with(&self, cli: &Path) -> HookRecord {
        match install(&Git::system().unwrap(), &self.repo, cli, None).unwrap() {
            InstallOutcome::Installed(r) => r,
            other => panic!("{other:?}"),
        }
    }

    fn install(&self) -> HookRecord {
        self.install_with(Path::new(TAMMA))
    }

    fn head(&self) -> String {
        git(&self.repo, &["rev-parse", "HEAD"])
    }

    fn stage(&self, rel: &str, unreadable: bool) {
        let path = self.repo.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "TOKEN=canary-value\n").unwrap();
        git(&self.repo, &["add", "--", rel]);
        #[cfg(unix)]
        if unreadable {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = unreadable;
    }
}

#[test]
fn a_staged_env_file_is_blocked_by_a_real_commit() {
    let fx = Fx::new();
    fx.install();
    let before = fx.head();
    fx.stage(".env", true);
    fx.stage("docs/notes.md", false);
    let out = commit(&fx.repo, &[]);
    assert!(!out.status.success(), "the commit went through");
    let err = stderr(&out);
    assert!(err.contains("Tamma stopped this commit"), "{err}");
    assert!(err.contains("  .env\n"), "{err}");
    assert!(!err.contains("notes.md"), "{err}");
    assert!(!err.contains("canary-value"), "contents are never read: {err}");
    assert_eq!(fx.head(), before);

    // --no-verify is still the person's choice.
    let out = commit(&fx.repo, &["--no-verify"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_ne!(fx.head(), before);
}

#[test]
fn a_clean_commit_goes_through_quietly() {
    let fx = Fx::new();
    fx.install();
    fx.stage("src/main.rs", false);
    fx.stage(".env.example", false);
    let out = commit(&fx.repo, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!stderr(&out).contains("Tamma"), "{}", stderr(&out));
}

#[test]
fn a_partial_commit_is_checked_against_the_index_git_is_committing() {
    let fx = Fx::new();
    fx.install();
    // Tracked earlier (with --no-verify), then changed and committed by path: Git commits from a
    // temporary index, which only the hook's environment names.
    fx.stage("prod.env", false);
    assert!(commit(&fx.repo, &["--no-verify"]).status.success());
    std::fs::write(fx.repo.join("prod.env"), "TOKEN=rotated\n").unwrap();
    let before = fx.head();
    let out = commit(&fx.repo, &["--", "prod.env"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("  prod.env\n"), "{}", stderr(&out));
    assert_eq!(fx.head(), before);
    let out = commit(&fx.repo, &["-a"]);
    assert!(!out.status.success());
    assert_eq!(fx.head(), before);
}

#[test]
fn a_linked_worktree_is_covered() {
    let fx = Fx::new();
    fx.install();
    let wt = fx.base.join("wt");
    git(
        &fx.repo,
        &["worktree", "add", "-q", "-b", "side", wt.to_str().unwrap()],
    );
    std::fs::write(wt.join("id_rsa"), "key\n").unwrap();
    git(&wt, &["add", "--", "id_rsa"]);
    let out = commit(&wt, &[]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("  id_rsa\n"), "{}", stderr(&out));
}

#[test]
fn a_chained_hook_still_runs_the_persons_own_lines() {
    let fx = Fx::new();
    let hook = tamma_git::secret_hook::hook_path(&Git::system().unwrap(), &fx.repo).unwrap();
    std::fs::write(&hook, "#!/bin/sh\necho ran > \"$(git rev-parse --git-dir)/mine-ran\"\n")
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let record = fx.install();
    assert_eq!(record.mode, tamma_git::secret_hook::HookMode::Chained);
    let marker = fx.repo.join(".git").join("mine-ran");

    fx.stage("credentials.json", false);
    let out = commit(&fx.repo, &[]);
    assert!(!out.status.success());
    assert!(!marker.exists(), "a blocked commit stops before their lines");

    git(&fx.repo, &["rm", "-q", "--cached", "--", "credentials.json"]);
    fx.stage("lib.rs", false);
    let out = commit(&fx.repo, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(marker.exists(), "their own hook ran after the check");
}

#[test]
fn a_missing_tamma_fails_open_with_one_line() {
    let fx = Fx::new();
    let gone = fx.base.join("Tamma App").join(if cfg!(windows) {
        "tamma.exe"
    } else {
        "tamma"
    });
    std::fs::create_dir_all(gone.parent().unwrap()).unwrap();
    std::fs::copy(TAMMA, &gone).unwrap();
    fx.install_with(&gone);
    std::fs::remove_file(&gone).unwrap();
    fx.stage(".env", true);
    let before = fx.head();
    let out = commit(&fx.repo, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_ne!(fx.head(), before);
    assert_eq!(stderr(&out).trim(), UNAVAILABLE_WARNING);
}

#[test]
fn hooks_remove_all_takes_tammas_hooks_out() {
    let fx = Fx::new();
    let record = fx.install();
    let home = fx.base.join("tamma-home");
    let mut store = Store::default();
    store.projects.insert(
        "p1".into(),
        ProjectHook {
            install: Some(record.clone()),
            state: Some("installed".into()),
            ..ProjectHook::default()
        },
    );
    store.save(&Store::path(&home)).unwrap();
    let out = Command::new(TAMMA)
        .args(["hooks", "remove", "--all", "--home"])
        .arg(&home)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!record.hook_path.exists());
    let after = Store::load(&Store::path(&home)).unwrap();
    assert_eq!(after.projects["p1"].install, None);
    assert!(after.enabled, "the switch stays as it was");
    // Commits are no longer checked.
    fx.stage(".env", true);
    assert!(commit(&fx.repo, &[]).status.success());
}
