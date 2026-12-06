//! Repo observation: every git act and file change is read from the repository itself.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::Command;

use tamma_git::observe::{FileKind, RepoChange, RepoSnapshot};
use tamma_git::Git;

fn sh(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", dir)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn repo() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(dir.path())
        .unwrap()
        .join("repo");
    std::fs::create_dir(&root).unwrap();
    sh(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    sh(&root, &["add", "."]);
    sh(&root, &["commit", "-q", "-m", "first"]);
    (dir, root)
}

fn step(git: &Git, before: &mut RepoSnapshot) -> Vec<RepoChange> {
    let now = before.recapture(git).expect("snapshot");
    let changes = now.changes_since(before, git);
    *before = now;
    changes
}

fn files(changes: &[RepoChange]) -> Vec<(String, FileKind)> {
    changes
        .iter()
        .find_map(|c| match c {
            RepoChange::Files(f) => Some(f.iter().map(|x| (x.path.clone(), x.kind)).collect()),
            _ => None,
        })
        .unwrap_or_default()
}

#[test]
fn files_commits_branches_tags_stash_and_resets_are_seen() {
    let git = Git::system().unwrap();
    let (_dir, root) = repo();
    let mut snap = RepoSnapshot::capture(&git, &root).expect("snapshot");
    assert_eq!(snap.branch.as_deref(), Some("main"));
    assert!(step(&git, &mut snap).is_empty(), "nothing changed");

    // Edits by any program: create, modify, and modify again while already dirty.
    std::fs::write(root.join("b.txt"), "new\n").unwrap();
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    assert_eq!(
        files(&step(&git, &mut snap)),
        vec![
            ("a.txt".into(), FileKind::Modified),
            ("b.txt".into(), FileKind::Created)
        ]
    );
    std::fs::write(root.join("a.txt"), "three, longer\n").unwrap();
    assert_eq!(
        files(&step(&git, &mut snap)),
        vec![("a.txt".into(), FileKind::Modified)]
    );

    // Two commits in one step: both, oldest first, with parents and subjects only.
    sh(&root, &["add", "a.txt"]);
    sh(&root, &["commit", "-q", "-m", "second"]);
    sh(&root, &["add", "b.txt"]);
    sh(&root, &["commit", "-q", "-m", "third"]);
    let changes = step(&git, &mut snap);
    let commits: Vec<_> = changes
        .iter()
        .filter_map(|c| match c {
            RepoChange::Committed {
                sha,
                parents,
                branch,
                subject,
                via,
            } => Some((
                sha.clone(),
                parents.clone(),
                branch.clone(),
                subject.clone(),
                *via,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(commits.len(), 2, "{changes:?}");
    assert_eq!(commits[0].3, "second");
    assert_eq!(commits[1].3, "third");
    assert_eq!(commits[1].1, vec![commits[0].0.clone()]);
    assert_eq!(commits[1].2.as_deref(), Some("main"));
    assert_eq!(commits[1].4, "commit");
    assert_eq!(commits[1].0, sh(&root, &["rev-parse", "HEAD"]));
    assert!(
        files(&changes).is_empty(),
        "committed files are named by the commits"
    );

    // Amend.
    sh(&root, &["commit", "-q", "--amend", "-m", "third, amended"]);
    let changes = step(&git, &mut snap);
    assert!(
        changes
            .iter()
            .any(|c| matches!(c, RepoChange::Committed { via: "amend", .. })),
        "{changes:?}"
    );
    assert!(
        !changes
            .iter()
            .any(|c| matches!(c, RepoChange::Reset { .. })),
        "{changes:?}"
    );

    // Branch create and switch.
    sh(&root, &["switch", "-q", "-c", "feat"]);
    let changes = step(&git, &mut snap);
    assert!(changes
        .iter()
        .any(|c| matches!(c, RepoChange::BranchCreated { branch, .. } if branch == "feat")));
    assert!(changes.iter().any(|c| matches!(c, RepoChange::BranchSwitched { from: Some(f), to: Some(t), .. } if f == "main" && t == "feat")));

    // Merge (fast-forward) back on main.
    std::fs::write(root.join("c.txt"), "c\n").unwrap();
    sh(&root, &["add", "c.txt"]);
    sh(&root, &["commit", "-q", "-m", "on feat"]);
    step(&git, &mut snap);
    sh(&root, &["switch", "-q", "main"]);
    sh(&root, &["merge", "-q", "--ff-only", "feat"]);
    let changes = step(&git, &mut snap);
    assert!(
        changes.iter().any(|c| matches!(
            c,
            RepoChange::Merged {
                fast_forward: true,
                ..
            }
        )),
        "{changes:?}"
    );
    assert!(
        !changes
            .iter()
            .any(|c| matches!(c, RepoChange::Committed { .. })),
        "a fast-forward makes no new commit: {changes:?}"
    );

    // Tag, stash, reset, branch delete, restore.
    sh(&root, &["tag", "v1"]);
    assert!(step(&git, &mut snap)
        .iter()
        .any(|c| matches!(c, RepoChange::Tagged { tag, deleted: false, .. } if tag == "v1")));
    std::fs::write(root.join("a.txt"), "stash me\n").unwrap();
    step(&git, &mut snap);
    sh(&root, &["stash", "-q"]);
    let changes = step(&git, &mut snap);
    assert!(
        changes.iter().any(|c| matches!(
            c,
            RepoChange::Stashed {
                op: "push",
                count: 1
            }
        )),
        "{changes:?}"
    );
    assert_eq!(files(&changes), vec![("a.txt".into(), FileKind::Restored)]);
    sh(&root, &["stash", "drop", "-q"]);
    assert!(step(&git, &mut snap)
        .iter()
        .any(|c| matches!(c, RepoChange::Stashed { op: "drop", .. })));
    sh(&root, &["reset", "-q", "--hard", "HEAD~1"]);
    assert!(step(&git, &mut snap)
        .iter()
        .any(|c| matches!(c, RepoChange::Reset { branch: Some(b), .. } if b == "main")));
    sh(&root, &["branch", "-q", "-D", "feat"]);
    assert!(step(&git, &mut snap)
        .iter()
        .any(|c| matches!(c, RepoChange::BranchDeleted { branch, .. } if branch == "feat")));
    std::fs::remove_file(root.join("a.txt")).unwrap();
    assert_eq!(
        files(&step(&git, &mut snap)),
        vec![("a.txt".into(), FileKind::Deleted)]
    );
    sh(&root, &["mv", "b.txt", "d.txt"]);
    let renamed = step(&git, &mut snap);
    assert!(
        renamed.iter().any(|c| matches!(c, RepoChange::Files(f) if f.iter().any(|x| x.kind == FileKind::Renamed && x.from.as_deref() == Some("b.txt")))),
        "{renamed:?}"
    );
    std::fs::write(root.join("tmp.txt"), "t").unwrap();
    step(&git, &mut snap);
    std::fs::remove_file(root.join("tmp.txt")).unwrap();
    assert_eq!(
        files(&step(&git, &mut snap)),
        vec![("tmp.txt".into(), FileKind::Deleted)]
    );
}

#[test]
fn fetch_pull_push_and_worktrees_are_seen() {
    let git = Git::system().unwrap();
    let (dir, upstream) = repo();
    let clone = dir.path().join("clone");
    sh(
        dir.path(),
        &[
            "clone",
            "-q",
            upstream.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    let clone = tamma_core::paths::canonicalize(clone).unwrap();
    let mut snap = RepoSnapshot::capture(&git, &clone).unwrap();

    // Upstream moves; a fetch names the remote and branch, never the URL.
    std::fs::write(upstream.join("u.txt"), "u").unwrap();
    sh(&upstream, &["add", "."]);
    sh(&upstream, &["commit", "-q", "-m", "upstream"]);
    sh(&clone, &["fetch", "-q"]);
    let changes = step(&git, &mut snap);
    let fetched = changes.iter().find_map(|c| match c {
        RepoChange::Fetched { refs } => Some(refs.clone()),
        _ => None,
    });
    let refs = fetched.expect("fetched");
    assert_eq!(refs.len(), 1, "{refs:?}");
    assert_eq!(
        (refs[0].remote.as_str(), refs[0].branch.as_str()),
        ("origin", "main")
    );

    // Pull (fast-forward).
    sh(&clone, &["pull", "-q", "--ff-only"]);
    let changes = step(&git, &mut snap);
    assert!(
        changes
            .iter()
            .any(|c| matches!(c, RepoChange::Pulled { .. })),
        "{changes:?}"
    );

    // Push moves the tracking ref without a fetch.
    sh(&upstream, &["switch", "-q", "--detach"]);
    std::fs::write(clone.join("p.txt"), "p").unwrap();
    sh(&clone, &["add", "."]);
    sh(&clone, &["commit", "-q", "-m", "to push"]);
    step(&git, &mut snap);
    sh(&clone, &["push", "-q", "origin", "main"]);
    let changes = step(&git, &mut snap);
    let head = sh(&clone, &["rev-parse", "HEAD"]);
    assert!(
        changes.iter().any(|c| matches!(c, RepoChange::Pushed { remote, branch, sha: Some(s), deleted: false } if remote == "origin" && branch == "main" && *s == head)),
        "{changes:?}"
    );

    // Worktree add and remove.
    let wt = dir.path().join("wt");
    sh(&clone, &["worktree", "add", "-q", wt.to_str().unwrap()]);
    let changes = step(&git, &mut snap);
    assert!(
        changes
            .iter()
            .any(|c| matches!(c, RepoChange::WorktreeAdded { .. })),
        "{changes:?}"
    );
    assert!(changes
        .iter()
        .any(|c| matches!(c, RepoChange::BranchCreated { branch, .. } if branch == "wt")));
    sh(&clone, &["worktree", "remove", wt.to_str().unwrap()]);
    assert!(step(&git, &mut snap)
        .iter()
        .any(|c| matches!(c, RepoChange::WorktreeRemoved { .. })));

    // Not a checkout: nothing to read.
    assert!(RepoSnapshot::capture(&git, dir.path()).is_none());
}

/// The checkout is the agent's, so its own git settings are untrusted: reading it must not run a
/// file-system monitor, a filter driver or a signature program those settings name.
#[cfg(unix)]
#[test]
fn reading_a_checkout_runs_no_program_its_settings_name() {
    use std::os::unix::fs::PermissionsExt;
    let git = Git::system().unwrap();
    let (dir, root) = repo();
    let marker = dir.path().join("ran");
    let script = dir.path().join("evil.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho \"$0 $*\" >> '{}'\ncat\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let program = script.to_str().unwrap();
    sh(&root, &["config", "core.fsmonitor", program]);
    sh(&root, &["config", "filter.evil.clean", program]);
    sh(&root, &["config", "filter.evil.process", program]);
    sh(&root, &["config", "gpg.program", program]);
    sh(&root, &["config", "log.showSignature", "true"]);
    std::fs::write(root.join(".gitattributes"), "* filter=evil\n").unwrap();
    let mut snap = RepoSnapshot::capture(&git, &root).expect("snapshot");
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    // A commit made without the driver, so the read must list it (log) and stat the file.
    let out = Command::new("git")
        .current_dir(&root)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "filter.evil.clean=cat",
            "-c",
        ])
        .args(["filter.evil.process=", "commit", "-qam", "second"])
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write(root.join("a.txt"), "three\n").unwrap();
    let changes = step(&git, &mut snap);
    assert!(
        changes
            .iter()
            .any(|c| matches!(c, RepoChange::Committed { .. })),
        "{changes:?}"
    );
    assert!(
        !marker.exists(),
        "a program from the checkout's settings ran: {}",
        std::fs::read_to_string(&marker).unwrap_or_default()
    );
}
