//! #591: two places that read a command line more loosely than the shell does.
//!
//! 1. `git diff`'s `requires_no_diff_program` guard took `--no-ext-diff` and `--no-textconv`
//!    after `--` as options. After `--` every word is a path, so the repository's external diff
//!    or text conversion program still runs.
//! 2. A `cd` the shell may not run (a redirection on it that can fail, a here-string, more than
//!    one folder) was taken as sure, so the part after its `&&` was judged as running for sure.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, CommandMap, MatchContext, ShippedLevels, ToolCall,
};

/// A git checkout as the run's folder, with `README.md` committed and `build/` untracked.
struct Repo {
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
        let root = std::fs::canonicalize(tmp.path()).unwrap().join("repo");
        std::fs::create_dir_all(root.join("build")).unwrap();
        std::fs::write(root.join("README.md"), "x\n").unwrap();
        std::fs::write(root.join("build/README.md"), "x\n").unwrap();
        // Files named like the two flags, so a path after `--` names a tracked file.
        std::fs::write(root.join("--no-ext-diff"), "x\n").unwrap();
        std::fs::write(root.join("--no-textconv"), "x\n").unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(
            &root,
            &["add", "--", "README.md", "--no-ext-diff", "--no-textconv"],
        );
        git(&root, &["commit", "-qm", "base"]);
        git(&root, &["commit", "-qm", "two", "--allow-empty"]);
        Self { _tmp: tmp, root }
    }

    fn classify_with(&self, ctx: &MatchContext, command: &str) -> (String, u8) {
        let cls = classify_call_with_map(
            shipped_matrix(),
            ctx,
            &ToolCall::Bash {
                command: command.to_owned(),
            },
            CommandMap::builtin_ref(),
            &ShippedLevels,
        );
        (cls.action_id, cls.level)
    }

    fn ctx(&self) -> MatchContext {
        MatchContext::for_run(&self.root)
            .with_project_root(&self.root)
            .with_log_fallbacks(false)
    }

    fn classify(&self, command: &str) -> (String, u8) {
        self.classify_with(&self.ctx(), command)
    }

    /// The repository's settings name an external diff program; no other program is set.
    fn classify_diff_program_on(&self, command: &str) -> (String, u8) {
        self.classify_with(&self.ctx().with_git_programs_off(false, true), command)
    }
}

// ---- Finding 1: `flags_off` past `--` ----

/// The control: both flags before `--` turn the program off, so the patch is a plain read.
#[test]
fn diff_flags_before_dd_turn_the_program_off() {
    let repo = Repo::new();
    let got =
        repo.classify_diff_program_on("git diff --no-ext-diff --no-textconv HEAD~1 -- README.md");
    assert_eq!(got, ("git.read".to_owned(), 1));
    // Without them the guard steps aside: the line is not the plain read.
    let got = repo.classify_diff_program_on("git diff HEAD~1 -- README.md");
    assert_ne!(got, ("git.read".to_owned(), 1));
}

/// After `--` the two words are paths: the external program still runs. Probed on the head:
/// the line was already `shell.run` 85 here, because a `git_path_in_repo` operand that starts
/// with `-` never matches; the guard itself is fixed too (see `diff_programs_off_by_flags`'s
/// unit test), so a looser path rule later cannot reopen it.
#[test]
fn diff_flags_after_dd_are_paths_not_options() {
    let repo = Repo::new();
    for line in [
        "git diff HEAD~1 -- --no-ext-diff --no-textconv",
        "git diff HEAD~1 -- README.md --no-ext-diff --no-textconv",
        "git diff --no-ext-diff HEAD~1 -- --no-textconv",
        "git diff --no-textconv HEAD~1 -- --no-ext-diff",
    ] {
        let got = repo.classify_diff_program_on(line);
        assert_ne!(got, ("git.read".to_owned(), 1), "{line}");
    }
}

// ---- Finding 2: `sure_cd` ----

/// The control: a first `cd` into an open folder still makes the part after `&&` sure.
#[test]
fn a_plain_first_cd_is_still_sure() {
    let repo = Repo::new();
    let line = format!("cd '{}' && f=README.md; cat \"$f\"", repo.root.display());
    assert_eq!(repo.classify(&line), ("fs.read".to_owned(), 1));
}

/// Each of these `cd`s may fail (or is not `cd <one folder>`), so `$f` may still be
/// `/etc/passwd` when `cat` runs. Probed on the head: only the here-string was taken as sure
/// (`fs.read` 1), because the here-string is dropped from the part's text and the rest reads
/// as `cd <folder>`. The others were already judged as unknown; they stay as regressions.
#[test]
fn a_cd_that_may_not_run_does_not_rebind() {
    let repo = Repo::new();
    let r = repo.root.display();
    for line in [
        // More than one folder: bash refuses (`too many arguments`).
        format!("f=/etc/passwd; cd '{r}' build && f=README.md; cat \"$f\""),
        // A redirection that may fail: the `cd` never runs.
        format!("f=/etc/passwd; cd '{r}' > /nonexistent/x && f=README.md; cat \"$f\""),
        format!("f=/etc/passwd; cd '{r}' 2>/dev/null && f=README.md; cat \"$f\""),
        format!("f=/etc/passwd; cd '{r}' < /nonexistent/x && f=README.md; cat \"$f\""),
        // A here-string is dropped from the text the matcher reads, but it is a redirection
        // the shell sets up (a temporary file) before the `cd` runs.
        format!("f=/etc/passwd; cd '{r}' <<< x && f=README.md; cat \"$f\""),
        // A quoted heredoc is dropped the same way.
        format!("f=/etc/passwd; cd '{r}' <<'EOF' && f=README.md; cat \"$f\"\nx\nEOF"),
        // Options are not a literal folder.
        format!("f=/etc/passwd; cd -P '{r}' && f=README.md; cat \"$f\""),
        format!("f=/etc/passwd; cd -L '{r}' && f=README.md; cat \"$f\""),
        format!("f=/etc/passwd; cd -- '{r}' && f=README.md; cat \"$f\""),
    ] {
        let (action, level) = repo.classify(&line);
        assert!(level >= 85, "{line}: {action} {level}");
    }
}

/// `cd DIR 2>/dev/null; rm x` and the like: after `;` the next part runs either way, in a
/// folder that is not known, so it is not judged as running in DIR.
#[test]
fn a_cd_with_a_redirection_then_semicolon_leaves_the_folder_unknown() {
    let repo = Repo::new();
    for line in [
        "cd /etc 2>/dev/null; cat passwd",
        "cd /etc > /dev/null; cat passwd",
        "cd /etc <<< x; cat passwd",
        "cd /etc build; cat passwd",
    ] {
        let (action, level) = repo.classify(line);
        assert_ne!((action.as_str(), level), ("fs.read", 1), "{line}");
    }
}
