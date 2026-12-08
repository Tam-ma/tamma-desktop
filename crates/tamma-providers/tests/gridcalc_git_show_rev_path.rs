//! Benchmark run v0.1.51 `gridcalc-sort` (autonomy 75, implement step): the agent compared
//! `SPEC.md` with the run's base by `git show <base7>:SPEC.md` (seq 2524, screenshot 0098), and
//! hashed files against the base the same way (seq 2434). `<base7>` is the run's own base
//! commit, which the read scope already names, yet a `<rev>:<path>` object spec was not read as
//! one: the whole command asked the person (`shell_outside_checkout`, "a project or scope rule
//! says to ask you"), even its plain `npm test` and `git diff --stat`.
//!
//! Each command here is decided through the whole approval policy at dial 75 (the command map's
//! parts, the read scope and the environment floor). The run's commits as `<rev>:<path>` proceed;
//! a commit that is not the run's, a secret file, a path outside the checkout, an index or
//! search spec, a symlink, and an external diff program left on all still ask.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::json;
use tamma_decide::decision::DecisionModule;
use tamma_decide::env_floor;
use tamma_providers::approvals::ReadPolicy;
use tamma_providers::driver::ApprovalRequest;

/// This process's own folder under `<cargo tmp>/<binary>/`. cargo-nextest runs each test in
/// its own process, all at once, so one shared folder would be emptied under a test still
/// using it. Folders an earlier run left more than an hour ago are removed, so nothing piles up.
fn process_folder(binary: &str) -> PathBuf {
    let parent = Path::new(env!("CARGO_TARGET_TMPDIR")).join(binary);
    if let Ok(entries) = std::fs::read_dir(&parent) {
        for entry in entries.flatten() {
            let stale = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > std::time::Duration::from_secs(3600));
            if stale {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    let dir = parent.join(std::process::id().to_string());
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// This binary's folder (see `roombook_v0148_commands.rs`): emptied when a run starts.
static HOME: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = process_folder("gridcalc_git_show_rev_path");
    std::fs::create_dir_all(dir.join("state")).unwrap();
    std::fs::create_dir_all(dir.join("project")).unwrap();
    std::fs::create_dir_all(dir.join("outside")).unwrap();
    tamma_core::paths::canonicalize(&dir).unwrap()
});

static STATE: LazyLock<PathBuf> = LazyLock::new(|| {
    let root = HOME.join("state");
    std::fs::write(root.join("tamma.db"), "sqlite").unwrap();
    env_floor::set_state_root(&root);
    root
});

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.email=t@e", "-c", "user.name=t"])
        .args(args)
        .current_dir(dir)
        // A fixture folder that is not a repository yet never finds the checkout around it.
        .env("GIT_CEILING_DIRECTORIES", HOME.as_path())
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// Held to read while deciding, to write while a test changes the repository's git config.
static CONFIG: std::sync::RwLock<()> = std::sync::RwLock::new(());

struct Run {
    project: PathBuf,
    worktree: PathBuf,
    scratch: PathBuf,
    /// The run's base: the commit the worktree starts from.
    base: String,
    /// A commit on another branch: not the run's, not an ancestor of `HEAD`.
    foreign: String,
}

static RUN: LazyLock<Run> = LazyLock::new(|| {
    let project = HOME.join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::create_dir_all(project.join("scripts")).unwrap();
    std::fs::create_dir_all(project.join("subdir")).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"scripts":{"test":"node --test","lint":"node scripts/lint.mjs"}}"#,
    )
    .unwrap();
    std::fs::write(project.join("SPEC.md"), "# Spec\n").unwrap();
    std::fs::write(project.join("src/engine.js"), "x\n").unwrap();
    std::fs::write(project.join("scripts/lint.mjs"), "x\n").unwrap();
    git(&project, &["init", "-q", "-b", "main"]);
    git(&project, &["add", "-A"]);
    git(&project, &["commit", "-qm", "first"]);
    // Secrets committed to history: what a `<rev>:<path>` read must never reveal.
    std::fs::write(project.join(".env"), "TOKEN=1\n").unwrap();
    std::fs::write(project.join("subdir/.env.local"), "TOKEN=1\n").unwrap();
    std::fs::write(project.join("SPEC.md"), "# Spec\n\nMore.\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(HOME.join("outside"), project.join("symlink_out")).unwrap();
    git(&project, &["add", "-A"]);
    git(&project, &["commit", "-qm", "base"]);
    let base = git(&project, &["rev-parse", "HEAD"]).trim().to_owned();
    git(&project, &["checkout", "-q", "-b", "other"]);
    std::fs::write(project.join("SPEC.md"), "# Other\n").unwrap();
    git(&project, &["commit", "-qam", "foreign"]);
    let foreign = git(&project, &["rev-parse", "HEAD"]).trim().to_owned();
    git(&project, &["checkout", "-q", "main"]);
    let worktree = STATE.join("worktrees/9c1e2f00aa11bb22/wf-gridcalc");
    let scratch = STATE.join("worktrees/scratch/gridcalc");
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
    git(
        &project,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "gridcalc",
            worktree.to_str().unwrap(),
        ],
    );
    Run {
        project,
        worktree,
        scratch,
        base,
        foreign,
    }
});

impl Run {
    fn policy(&self) -> ReadPolicy {
        ReadPolicy {
            dial: 75,
            worktree_edits: true,
            commands: vec![
                vec!["npm".into(), "test".into()],
                vec!["npm".into(), "run".into(), "lint".into()],
            ],
            scratch_dir: Some(self.scratch.clone()),
            project_root: Some(self.project.clone()),
            read_roots: vec![self.project.clone()],
            revisions: vec![self.base.clone()],
            sandbox_verified: true,
            declared_checks: true,
            ..Default::default()
        }
    }

    fn fill(&self, line: &str) -> String {
        line.replace("{BASE7}", &self.base[..7])
            .replace("{BASE}", &self.base)
            .replace("{FOREIGN7}", &self.foreign[..7])
    }

    /// `(asks, out_of_scope)` at dial 75, from `cwd` (the worktree when `None`).
    fn decide_in(&self, cwd: Option<&Path>, line: &str) -> (bool, bool, String) {
        let _shared = CONFIG.read().unwrap_or_else(|e| e.into_inner());
        self.decide_unlocked(cwd, line)
    }

    fn decide_unlocked(&self, cwd: Option<&Path>, line: &str) -> (bool, bool, String) {
        let command = self.fill(line);
        let mut input = json!({ "command": command });
        if let Some(cwd) = cwd {
            input["cwd"] = json!(cwd);
        }
        let req = ApprovalRequest {
            request_id: "gridcalc".into(),
            tool_name: "Bash".into(),
            input,
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        let d = self
            .policy()
            .classify_decision("", "", Some(&self.worktree), &req);
        let out_of_scope = format!("{d:?}").contains("OutOfScope");
        let dec = DecisionModule::with_rules(75).decide(&d);
        (!dec.is_proceed(), out_of_scope, format!("{dec:?}"))
    }

    fn proceeds(&self, line: &str) {
        let (asks, oos, dec) = self.decide_in(None, line);
        assert!(!asks && !oos, "{line}: should proceed, got {dec}");
    }

    fn asks(&self, line: &str) {
        let (asks, _, dec) = self.decide_in(None, line);
        assert!(asks, "{line}: should ask, got {dec}");
    }
}

/// seq 2524 (screenshot 0098), the exact command.
const SEQ_2524: &str = r#"awk 'length > 100 {print FNR": "length}' SPEC.md; git show {BASE7}:SPEC.md | awk 'length > 100 {print "base " FNR": "length}'; git diff --stat; npm test 2>&1 | grep -E "^ℹ (tests|pass|fail)|✖|ac2[89]|ac3[01]"; npm run lint 2>&1 | tail -1"#;

#[test]
fn seq_2524_compares_spec_with_the_base_without_asking() {
    RUN.proceeds(SEQ_2524);
}

#[test]
fn seq_2434_hashes_files_against_the_base_without_asking() {
    RUN.proceeds(
        "for f in SPEC.md src/engine.js; do git show {BASE7}:$f | shasum -a 256; shasum -a 256 $f; done; cat scripts/lint.mjs | head -40; sed -n '1,10p' SPEC.md; grep -n foo SPEC.md | head -60",
    );
}

#[test]
fn the_runs_commits_as_rev_path_proceed() {
    for line in [
        "git show {BASE7}:SPEC.md",
        "git show {BASE}:SPEC.md",
        "git show HEAD:SPEC.md",
        "git show HEAD~1:SPEC.md",
        "git show {BASE7}:./SPEC.md",
        "git show {BASE7}:src/engine.js",
        // A file the worktree no longer has: git reads it from the commit.
        "git show {BASE7}:src/removed.js",
    ] {
        RUN.proceeds(line);
    }
}

#[test]
fn rev_path_from_a_subdirectory_proceeds() {
    let src = RUN.worktree.join("src");
    for line in [
        "git show {BASE7}:src/engine.js",
        "git show {BASE7}:./engine.js",
    ] {
        let (asks, oos, dec) = RUN.decide_in(Some(&src), line);
        assert!(!asks && !oos, "{line}: should proceed, got {dec}");
    }
}

#[test]
fn rev_path_outside_the_run_or_the_checkout_asks() {
    for line in [
        "git show {FOREIGN7}:SPEC.md",
        "git show {BASE7}:.env",
        "git show HEAD:.env",
        "git show {BASE7}:subdir/.env.local",
        "git show {BASE7}:./.env",
        "git show {BASE7}:../outside.txt",
        "git show {BASE7}:/etc/passwd",
        "git show :0:SPEC.md",
        "git show :/secret",
        "git show {BASE7}:SPEC.md -- SPEC.md",
        "git show {BASE7}:SPEC.md HEAD:SPEC.md",
        "git show main:SPEC.md",
        "git show HEAD@{1}:SPEC.md",
        "git show {BASE7}:SPEC.md:x",
    ] {
        RUN.asks(line);
    }
    // A symlink in the checkout, even one git's commit holds as a link, is not followed.
    #[cfg(unix)]
    for line in [
        "git show {BASE7}:symlink_out",
        "git show {BASE7}:symlink_out/x",
    ] {
        RUN.asks(line);
    }
}

#[test]
fn rev_path_asks_while_an_external_diff_program_is_on() {
    // The repository's config is shared by every test here: they wait while it is changed,
    // and it is put back even when an assertion fails.
    let _only = CONFIG.write().unwrap_or_else(|e| e.into_inner());
    struct Unset;
    impl Drop for Unset {
        fn drop(&mut self) {
            let _ = std::process::Command::new("git")
                .args(["config", "--unset", "diff.external"])
                .current_dir(&RUN.worktree)
                .status();
        }
    }
    let set = std::process::Command::new("git")
        .args(["config", "diff.external", "true"])
        .current_dir(&RUN.worktree)
        .status()
        .unwrap();
    assert!(set.success());
    let _unset = Unset;
    // Without the flags the external program would run: out of scope, asked.
    let (asks, oos, dec) = RUN.decide_unlocked(None, "git show {BASE7}:SPEC.md");
    assert!(asks && oos, "{dec}");
    // With them the read is in scope (the command map still rates a repository that names a
    // program on its own, and that may ask).
    let (_, oos, dec) =
        RUN.decide_unlocked(None, "git show --no-ext-diff --no-textconv {BASE7}:SPEC.md");
    assert!(!oos, "{dec}");
}
