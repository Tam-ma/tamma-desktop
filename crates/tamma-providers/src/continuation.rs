//! What an account that takes over a request partway is told about the working folder: the
//! branch, and the files changed since the request started (against the commit it started
//! from, so commits the first account made are counted too, plus new untracked files).
//!
//! Git runs through [`repo_guard::for_checks`] (the checkout's own hooks, filters and
//! replacement objects stay off) with a short time limit; any failure just leaves the facts out.

use std::path::Path;
use std::time::Duration;

use tamma_git::runner::split_nul;
use tamma_git::{repo_guard, Git};

const GIT_TIMEOUT: Duration = Duration::from_secs(10);
const GIT_OUTPUT_MAX: usize = 256 * 1024;

/// The working folder when a request stopped partway.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Workspace {
    pub branch: Option<String>,
    /// `git diff --name-status` lines against the base, then `?? path` for untracked files.
    pub files_changed: Vec<String>,
}

fn guarded(dir: &Path) -> Option<Git> {
    let git = Git::system().ok()?;
    repo_guard::for_checks(&git, dir, false).ok()
}

/// The commit a request starts from (`None` outside a Git checkout or on an unborn branch).
pub(crate) fn base_commit(dir: &Path) -> Option<String> {
    guarded(dir)?.head(dir).ok().flatten()
}

/// The branch and the files changed since `base` (since the last commit without one).
pub(crate) fn workspace(dir: &Path, base: Option<&str>) -> Workspace {
    let Some(git) = guarded(dir) else {
        return Workspace::default();
    };
    let run = |args: &[&str]| -> Option<Vec<u8>> {
        // Only reads: `symbolic-ref -q`, `diff --name-status` and `ls-files` change nothing.
        let (out, _) = git
            .cmd(dir)
            .args(args)
            .timeout(GIT_TIMEOUT)
            .run_allow_fail_bounded(GIT_OUTPUT_MAX)
            .ok()?;
        out.success().then_some(out.stdout)
    };
    let branch = run(&["symbolic-ref", "--short", "-q", "HEAD"])
        .map(|b| String::from_utf8_lossy(&b).trim().to_owned())
        .filter(|b| !b.is_empty());
    let against = base.unwrap_or("HEAD");
    let mut files_changed = Vec::new();
    if let Some(out) = run(&["diff", "--name-status", "--no-renames", "-z", against, "--"]) {
        let mut fields = split_nul(&out).filter(|f| !f.is_empty());
        while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
            files_changed.push(format!(
                "{}\t{}",
                String::from_utf8_lossy(status),
                String::from_utf8_lossy(path)
            ));
        }
    }
    if let Some(out) = run(&["ls-files", "--others", "--exclude-standard", "-z"]) {
        files_changed.extend(
            split_nul(&out)
                .filter(|f| !f.is_empty())
                .map(|p| format!("??\t{}", String::from_utf8_lossy(p))),
        );
    }
    Workspace {
        branch,
        files_changed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn names_the_branch_and_every_change_since_the_base_commit() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        git(d, &["init", "-q", "-b", "feature/x"]);
        std::fs::write(d.join("kept.txt"), "a").unwrap();
        std::fs::write(d.join("gone.txt"), "a").unwrap();
        git(d, &["add", "."]);
        git(d, &["commit", "-q", "-m", "base"]);
        let base = base_commit(d).expect("base commit");

        // Committed partway, then edited, deleted and created without committing.
        std::fs::write(d.join("committed.txt"), "c").unwrap();
        git(d, &["add", "committed.txt"]);
        git(d, &["commit", "-q", "-m", "partway"]);
        std::fs::write(d.join("kept.txt"), "b").unwrap();
        std::fs::remove_file(d.join("gone.txt")).unwrap();
        std::fs::write(d.join("new file.txt"), "n").unwrap();

        let w = workspace(d, Some(&base));
        assert_eq!(w.branch.as_deref(), Some("feature/x"));
        assert_eq!(
            w.files_changed,
            vec![
                "A\tcommitted.txt".to_owned(),
                "D\tgone.txt".to_owned(),
                "M\tkept.txt".to_owned(),
                "??\tnew file.txt".to_owned(),
            ]
        );
    }

    /// A repository nested in the checkout has its own settings; a plain `git diff` runs `git
    /// status` in it, and so its own `filter.<name>.clean`. Nobody approved that. Its moved
    /// pointer is still named.
    #[cfg(unix)]
    #[test]
    fn a_nested_repositorys_own_filter_never_runs_and_its_moved_pointer_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let ran = dir.path().join("ran");
        let d = &dir.path().join("repo");
        let n = &d.join("n");
        std::fs::create_dir_all(n).unwrap();
        git(d, &["init", "-q", "-b", "main"]);
        git(n, &["init", "-q", "-b", "main"]);
        std::fs::write(n.join("v.x"), "v").unwrap();
        std::fs::write(n.join(".gitattributes"), "*.x filter=own\n").unwrap();
        git(n, &["add", "."]);
        git(n, &["commit", "-q", "-m", "nested"]);
        git(d, &["add", "n"]);
        git(d, &["commit", "-q", "-m", "base"]);
        let program = format!("touch '{}'; cat", ran.display());
        git(n, &["config", "filter.own.clean", &program]);
        // A new time: git has to read the file again, through the filter.
        let later = std::time::SystemTime::now() + Duration::from_secs(3600);
        let file = std::fs::File::options().write(true).open(n.join("v.x"));
        file.unwrap().set_modified(later).unwrap();
        let _ = std::fs::remove_file(&ran);

        let base = base_commit(d).expect("base commit");
        assert_eq!(
            workspace(d, Some(&base)).files_changed,
            Vec::<String>::new()
        );
        assert!(!ran.exists(), "the nested repository's filter ran");
        // Control: a plain diff does run it.
        git(d, &["--no-optional-locks", "diff", "--quiet"]);
        assert!(ran.exists());

        git(n, &["commit", "-q", "--allow-empty", "-m", "moved"]);
        std::fs::remove_file(&ran).unwrap();
        assert_eq!(workspace(d, Some(&base)).files_changed, ["M\tn"]);
        assert!(!ran.exists(), "the nested repository's filter ran");
    }

    #[test]
    fn outside_a_checkout_it_names_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(base_commit(dir.path()), None);
        assert_eq!(workspace(dir.path(), None), Workspace::default());
    }
}
