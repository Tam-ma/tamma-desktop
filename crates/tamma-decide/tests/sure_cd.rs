//! An assignment after `cd DIR &&` binds only when that `cd` surely runs: the line's first part,
//! into a folder that is there and can be entered. Otherwise the name keeps whatever it held, and
//! a read of it is judged as unknown, as on main.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/foreign_env.rs"]
mod foreign_env;
#[path = "support/walk_budget.rs"]
mod walk_budget;

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_decide::matrix::host_disk::{hermetic_env, HermeticEnv};
use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, CommandMap, ShippedLevels, ToolCall,
};

/// A git checkout as the run's folder, with `README.md` committed and `build/` untracked.
struct Repo {
    /// The test's own environment: none of this process's variables (`foreign_env`).
    _env: HermeticEnv,
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

fn git(dir: &Path, args: &[&str]) {
    let st = Command::new("git")
        .args(["-c", "user.email=t@e", "-c", "user.name=t"])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

impl Repo {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(tmp.path())
            .unwrap()
            .join("repo");
        std::fs::create_dir_all(root.join("build")).unwrap();
        std::fs::write(root.join("README.md"), "x\n").unwrap();
        std::fs::write(root.join("build/README.md"), "x\n").unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["add", "README.md"]);
        git(&root, &["commit", "-qm", "base"]);
        Self {
            _env: hermetic_env(&[]),
            _tmp: tmp,
            root,
        }
    }

    fn classify(&self, command: &str) -> (String, u8) {
        let ctx = walk_budget::for_run(&self.root)
            .with_project_root(&self.root)
            .with_log_fallbacks(false);
        let cls = classify_call_with_map(
            shipped_matrix(),
            &ctx,
            &ToolCall::Bash {
                command: command.to_owned(),
            },
            CommandMap::builtin_ref(),
            &ShippedLevels,
        );
        (cls.action_id, cls.level)
    }
}

/// The plain case still binds: the line starts with a `cd` into a folder that is there.
#[test]
fn an_assignment_after_a_first_cd_into_an_open_folder_binds() {
    let repo = Repo::new();
    let line = format!("cd '{}' && f=README.md; cat \"$f\"", repo.root.display());
    assert_eq!(repo.classify(&line), ("fs.read".to_owned(), 0));
}

/// An earlier part removes the folder, so the `cd` fails when the line runs and `$f` is still
/// `/etc/passwd`.
#[test]
fn a_cd_into_a_folder_the_line_removed_first_does_not_rebind() {
    let repo = Repo::new();
    let (action, level) =
        repo.classify("f=/etc/passwd; rm -r build; cd build && f=README.md; cat \"$f\"");
    assert_eq!((action.as_str(), level), ("fs.read.outside", 90));
}

/// A folder that can be listed but not entered (no search bit): `cd` fails there.
#[cfg(unix)]
#[test]
fn a_cd_into_a_folder_that_cannot_be_entered_does_not_rebind() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let locked = repo.root.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("README.md"), "x\n").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o444)).unwrap();
    let got = repo.classify("f=/etc/passwd; cd locked && f=README.md; cat \"$f\"");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(got, ("fs.read.outside".to_owned(), 90));
}

/// `! cd DIR` turns the `cd`'s success into a failure, so the part after `&&` never runs and `$f`
/// keeps what it held, whatever the folder.
#[test]
fn a_negated_cd_does_not_rebind() {
    let repo = Repo::new();
    for line in [
        "f=/etc/passwd; ! cd build && f=README.md; cat \"$f\"",
        "f=/etc/passwd; !  cd build && f=README.md; cat \"$f\"",
    ] {
        assert_eq!(
            repo.classify(line),
            ("fs.read.outside".to_owned(), 90),
            "{line}"
        );
    }
    // A `cd` with a substitution or heredoc on it is never `cd <literal folder>`, so it is never
    // sure, negated or not.
    for line in [
        "f=/etc/passwd; ! cd build$(x=1) && f=README.md; cat \"$f\"",
        "f=/etc/passwd; ! cd build \"$(x=1)\" && f=README.md; cat \"$f\"",
        "f=/etc/passwd; ! cd build <<EOF && f=README.md; cat \"$f\"\n$(x=1)\nEOF",
    ] {
        let (action, level) = repo.classify(line);
        assert!(level >= 85, "{line}: {action} {level}");
    }
    let line = format!("! cd '{}' && f=README.md; cat \"$f\"", repo.root.display());
    let (action, level) = repo.classify(&line);
    assert!(level >= 85, "{line}: {action} {level}");
}

/// Every other test here reads the same with every single-letter name set in this process's
/// environment, as a CI job's `env:` may set `T`.
#[test]
fn the_tests_read_the_same_with_short_names_set() {
    foreign_env::rerun_with_short_names_set("the_tests_read_the_same_with_short_names_set");
}
