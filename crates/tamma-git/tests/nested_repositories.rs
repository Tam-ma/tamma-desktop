//! A repository nested in a checkout (a gitlink: `git init n && git add n`, no real submodule
//! needed) has settings of its own. Git runs `git status` inside it for a plain `diff`,
//! `status` or `add` of the outer checkout, and that runs the nested repository's own
//! `filter.<name>.clean`. Nothing Tamma reads or stages may start it, and what changed in the
//! nested repository is still reported.
#![cfg(unix)]
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use tamma_git::{
    hygiene, CheckoutMode, CreateRequest, Dirt, Git, GitError, IntegrationMode, Landing,
    RemoveOptions, RootBlock, RootUpdate, Workspace, WorkspaceConfig, WorktreeRecord,
};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Commits a nested repository at `checkout/n`, tracked by the checkout as a gitlink.
fn add_nested(checkout: &Path) -> PathBuf {
    let nested = checkout.join("n");
    std::fs::create_dir(&nested).unwrap();
    git(&nested, &["init", "-q", "-b", "main"]);
    std::fs::write(nested.join("v.x"), "v\n").unwrap();
    std::fs::write(nested.join(".gitattributes"), "*.x filter=own\n").unwrap();
    git(&nested, &["add", "-A"]);
    git(&nested, &["commit", "-q", "-m", "nested"]);
    git(checkout, &["add", "n"]);
    git(checkout, &["commit", "-q", "--no-verify", "-m", "track n"]);
    nested
}

/// The nested repository's own program, and the file it leaves when it runs.
struct Armed {
    nested: PathBuf,
    ran: PathBuf,
}

impl Armed {
    /// Names a `clean` filter in the nested repository's own settings and gives the filtered
    /// file a new time, so a `git status` in there has to read it again, through the filter.
    fn new(nested: &Path, ran: PathBuf) -> Armed {
        let program = format!("touch '{}'; cat", ran.display());
        git(nested, &["config", "filter.own.clean", &program]);
        std::fs::File::options()
            .write(true)
            .open(nested.join("v.x"))
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(3600))
            .unwrap();
        let _ = std::fs::remove_file(&ran);
        Armed {
            nested: nested.to_owned(),
            ran,
        }
    }

    /// The program did not run; a plain `git status` of `checkout` does run it, so the case
    /// was a real one.
    fn assert_never_ran(&self, what: &str, checkout: &Path) {
        assert!(
            !self.ran.exists(),
            "{what} ran the nested repository's filter"
        );
        git(checkout, &["status", "--porcelain"]);
        assert!(self.ran.exists(), "{what}: the fixture runs nothing");
        std::fs::remove_file(&self.ran).unwrap();
    }

    /// Moves the nested repository to a new commit: its pointer in the checkout changed.
    fn move_pointer(&self) {
        let args = [
            "commit",
            "-q",
            "--allow-empty",
            "--no-verify",
            "-m",
            "moved",
        ];
        git(&self.nested, &args);
        let _ = std::fs::remove_file(&self.ran);
    }
}

struct Fx {
    tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    ws: Workspace,
}

impl Fx {
    fn new() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "core.autocrlf", "false"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        for file in ["a.txt", "gone.txt"] {
            std::fs::write(repo.join(file), "a\n").unwrap();
        }
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let ws = Workspace::open(WorkspaceConfig::new(root.join("worktrees"))).unwrap();
        Fx {
            tmp,
            root,
            repo,
            ws,
        }
    }

    fn worktree(&self) -> WorktreeRecord {
        self.worktree_for("nested")
    }

    fn worktree_for(&self, workflow: &str) -> WorktreeRecord {
        self.ws
            .create(&CreateRequest {
                repo_path: self.repo.clone(),
                workflow_id: workflow.into(),
                base_ref: "refs/heads/main".into(),
                mode: CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap()
    }

    /// [`Armed`] in a nested repository of `checkout`.
    fn arm(&self, checkout: &Path) -> Armed {
        let nested = add_nested(checkout);
        Armed::new(&nested, self.tmp.path().join("ran"))
    }
}

#[test]
fn commit_candidates_never_enter_a_nested_repository() {
    let fx = Fx::new();
    let armed = fx.arm(&fx.repo);
    let system = Git::system().unwrap();
    let names = || -> Vec<String> {
        hygiene::commit_candidates(&system, &fx.repo)
            .unwrap()
            .entries
            .into_iter()
            .map(|e| e.path)
            .collect()
    };
    std::fs::write(fx.repo.join("a.txt"), "b\n").unwrap();
    assert_eq!(names(), ["a.txt"]);
    armed.assert_never_ran("commit_candidates", &fx.repo);

    // A moved pointer is still a candidate, whatever the checkout's own settings ignore.
    armed.move_pointer();
    git(&fx.repo, &["config", "submodule.n.ignore", "all"]);
    git(&fx.repo, &["config", "diff.ignoreSubmodules", "all"]);
    std::fs::write(
        fx.repo.join(".gitmodules"),
        "[submodule \"n\"]\n\tpath = n\n\turl = ./n\n\tignore = all\n",
    )
    .unwrap();
    assert_eq!(names(), ["a.txt", "n", ".gitmodules"]);
    assert!(!armed.ran.exists());
    // Staged, it is too.
    let oid = git(&armed.nested, &["rev-parse", "HEAD"]);
    let entry = format!("160000,{oid},n");
    git(&fx.repo, &["update-index", "--cacheinfo", &entry]);
    let staged = hygiene::staged(&system, &fx.repo).unwrap();
    assert_eq!(staged.entries.len(), 1);
    assert_eq!(staged.entries[0].path, "n");
    assert!(!armed.ran.exists());
}

#[test]
fn a_snapshot_never_enters_a_nested_repository_and_records_what_add_does() {
    let fx = Fx::new();
    let rec = fx.worktree();
    let wt = &rec.worktree_path;
    let armed = fx.arm(wt);
    armed.move_pointer();
    std::fs::write(wt.join("a.txt"), "b\n").unwrap();
    std::fs::remove_file(wt.join("gone.txt")).unwrap();
    std::fs::write(wt.join("new file.txt"), "n\n").unwrap();

    let snap = fx.ws.snapshot(wt).unwrap();
    armed.assert_never_ran("snapshot", wt);
    git(wt, &["add", "-A"]);
    assert_eq!(
        snap.tree,
        git(wt, &["write-tree"]),
        "what `git add -A` stages"
    );
}

/// What the child holds is committed, a moved nested repository too, without looking inside.
#[test]
fn a_merge_back_never_enters_a_nested_repository() {
    // `git add` looks inside one only while its pointer has not moved.
    for moved in [false, true] {
        merge_back_with_a_nested_repository(moved);
    }
}

fn merge_back_with_a_nested_repository(moved: bool) {
    let fx = Fx::new();
    let rec = fx.worktree();
    let wt = &rec.worktree_path;
    let armed = fx.arm(wt);
    if moved {
        armed.move_pointer();
    }
    std::fs::write(wt.join("a.txt"), "b\n").unwrap();
    std::fs::remove_file(wt.join("gone.txt")).unwrap();
    std::fs::write(wt.join("new file.txt"), "n\n").unwrap();

    let out = fx
        .ws
        .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"))
        .unwrap();
    armed.assert_never_ran("merge_back", wt);
    assert_eq!(
        git(
            wt,
            &[
                "show",
                "--format=",
                "--name-status",
                "--no-renames",
                &out.commit
            ]
        ),
        format!(
            "M\ta.txt\nD\tgone.txt\n{}A\tnew file.txt",
            if moved { "M\tn\n" } else { "" }
        )
    );
    let pointer = format!("{}:n", out.commit);
    assert_eq!(
        git(wt, &["rev-parse", &pointer]),
        git(&armed.nested, &["rev-parse", "HEAD"])
    );
}

/// Whether a checkout may be removed or moved depends on this, so edits inside a nested
/// repository still count, however deep; they are found without running its programs.
#[test]
fn edits_inside_a_nested_repository_still_make_a_checkout_dirty() {
    let fx = Fx::new();
    let rec = fx.worktree();
    let wt = &rec.worktree_path;
    let armed = fx.arm(wt);
    assert!(!fx.ws.is_dirty(wt).unwrap());
    armed.assert_never_ran("is_dirty", wt);

    let new = armed.nested.join("new.txt");
    std::fs::write(&new, "n\n").unwrap();
    assert!(fx.ws.is_dirty(wt).unwrap(), "a new file inside");
    armed.assert_never_ran("is_dirty", wt);
    std::fs::remove_file(new).unwrap();

    let tracked = armed.nested.join("v.x");
    // As long as before, so git has to read it, through the filter, to see the edit.
    std::fs::write(&tracked, "e\n").unwrap();
    assert!(fx.ws.is_dirty(wt).unwrap(), "an edit inside");
    armed.assert_never_ran("is_dirty", wt);
    std::fs::write(&tracked, "v\n").unwrap();
    assert!(!fx.ws.is_dirty(wt).unwrap());

    // One level further down.
    let deep = add_nested(&armed.nested);
    let oid = git(&armed.nested, &["rev-parse", "HEAD"]);
    let entry = format!("160000,{oid},n");
    git(wt, &["update-index", "--cacheinfo", &entry]);
    git(wt, &["commit", "-q", "--no-verify", "-m", "n moved"]);
    let armed = Armed::new(&armed.nested, armed.ran.clone());
    assert!(!fx.ws.is_dirty(wt).unwrap());
    std::fs::write(deep.join("v.x"), "edited\n").unwrap();
    assert!(fx.ws.is_dirty(wt).unwrap(), "an edit two levels down");
    armed.assert_never_ran("is_dirty", wt);
}

/// One that is not checked out (a sparse checkout leaves it out) holds nothing to change, with
/// its folder gone or a file there instead.
#[test]
fn a_nested_repository_that_is_not_there_is_not_dirty() {
    let fx = Fx::new();
    let rec = fx.worktree();
    let wt = &rec.worktree_path;
    let nested = add_nested(wt);
    git(wt, &["update-index", "--skip-worktree", "n"]);
    std::fs::remove_dir_all(&nested).unwrap();
    assert_eq!(fx.ws.dirt(wt).unwrap(), None);
    std::fs::write(&nested, "a file\n").unwrap();
    assert_eq!(fx.ws.dirt(wt).unwrap(), None);
}

/// A nested repository that can't be asked safely (here a partial clone, which could fetch)
/// counts as changed.
#[test]
fn a_nested_repository_that_cannot_be_asked_counts_as_dirty() {
    let fx = Fx::new();
    let rec = fx.worktree();
    let nested = add_nested(&rec.worktree_path);
    assert!(!fx.ws.is_dirty(&rec.worktree_path).unwrap());
    git(&nested, &["config", "remote.origin.promisor", "true"]);
    assert!(fx.ws.is_dirty(&rec.worktree_path).unwrap());
}

/// Such a repository stops removal, landing and a merge into its checkout, and
/// nothing is changed. Which one it is comes apart from the message.
#[test]
fn a_nested_repository_that_cannot_be_asked_blocks_removal_landing_and_merging() {
    let fx = Fx::new();
    let rec = fx.worktree();
    let wt = &rec.worktree_path;
    std::fs::write(wt.join("a.txt"), "b\n").unwrap();
    git(wt, &["commit", "-q", "--no-verify", "-a", "-m", "work"]);
    let unaskable = |checkout: &Path| {
        let nested = add_nested(checkout);
        git(&nested, &["config", "remote.origin.promisor", "true"]);
        nested
    };
    // Errors reach events and models: they say there is one, never which.
    let generic = |message: &str| {
        assert!(
            message.contains("a repository nested") && message.contains("checked safely"),
            "{message}"
        );
        assert!(!message.contains("\"n\""), "{message}");
    };

    // Landing in the person's checkout. The work contains the root's tip, so only the nested
    // repository stands in the way.
    unaskable(&fx.repo);
    let before = git(&fx.repo, &["rev-parse", "main"]);
    git(wt, &["merge", "-q", "--no-edit", "main"]);
    let work = git(wt, &["rev-parse", "HEAD"]);
    let (landing, root) = fx.ws.land_local_into_root(&fx.repo, "main", &work).unwrap();
    assert_eq!(landing, Landing::ReadyToMerge);
    assert_eq!(root, Some(RootUpdate::Blocked(RootBlock::NestedChanges)));
    generic(RootBlock::NestedChanges.reason());
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]), before);
    assert_eq!(
        std::fs::read_to_string(fx.repo.join("a.txt")).unwrap(),
        "a\n"
    );

    // Merging a child into a checkout Tamma manages.
    let child = fx.worktree_for("child");
    std::fs::remove_dir(wt.join("n")).unwrap();
    git(wt, &["rm", "-q", "--cached", "n"]);
    git(wt, &["commit", "-q", "--no-verify", "-m", "no n"]);
    let inside = unaskable(wt);
    let tip = git(wt, &["rev-parse", "HEAD"]);
    std::fs::write(child.worktree_path.join("c.txt"), "c\n").unwrap();
    let err = fx.ws.merge_back(&child.worktree_id, wt, None).unwrap_err();
    assert!(
        matches!(err, GitError::ParentNested(_)),
        "expected ParentNested error"
    );
    generic(&err.to_string());
    assert_eq!(err.nested().as_deref(), Some("\"n\""));
    assert_eq!(git(wt, &["rev-parse", "HEAD"]), tip);

    // Removing the checkout it is in.
    let err = fx
        .ws
        .remove(&rec.worktree_id, &RemoveOptions::default())
        .unwrap_err();
    assert!(
        matches!(err, GitError::Dirty { nested: true, .. }),
        "expected Dirty(nested: true) error"
    );
    generic(&err.to_string());
    assert_eq!(
        fx.ws.dirt(wt).unwrap(),
        Some(Dirt::Nested(vec!["n".into()]))
    );
    assert!(inside.join("v.x").exists());
}

/// `git add` can fail with part of the changes staged (`add.ignoreErrors`, set by the
/// repository). Tamma reports the failure, commits nothing, and puts the index back as it was:
/// what the agent had staged stays, and nothing else does.
#[test]
fn a_failed_add_is_never_followed_by_a_commit_of_what_it_staged() {
    use std::os::unix::fs::PermissionsExt;
    for with_nested in [false, true] {
        let fx = Fx::new();
        git(&fx.repo, &["config", "add.ignoreErrors", "true"]);
        let rec = fx.worktree();
        let wt = &rec.worktree_path;
        if with_nested {
            add_nested(wt);
        }
        let head = git(wt, &["rev-parse", "HEAD"]);
        let main = git(&fx.repo, &["rev-parse", "main"]);
        std::fs::write(wt.join("gone.txt"), "changed\n").unwrap();
        let locked = wt.join("gone.txt");
        std::fs::set_permissions(&locked, PermissionsExt::from_mode(0o000)).unwrap();

        std::fs::write(wt.join("a.txt"), "on disk\n").unwrap();
        // The control: plain git fails here and does stage the other file.
        let add = Command::new("git")
            .current_dir(wt)
            .args(["add", "-A"])
            .output()
            .unwrap();
        assert!(!add.status.success());
        assert_eq!(git(wt, &["show", ":a.txt"]), "on disk");
        git(wt, &["reset", "-q"]);

        // The agent staged a version that is nowhere else: the file moved on since.
        std::fs::write(wt.join("a.txt"), "staged\n").unwrap();
        git(wt, &["add", "a.txt"]);
        std::fs::write(wt.join("a.txt"), "on disk\n").unwrap();
        let staged = git(wt, &["ls-files", "--stage"]);
        let index = PathBuf::from(git(
            wt,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        ));
        std::fs::set_permissions(&index, PermissionsExt::from_mode(0o640)).unwrap();
        // Git compares the index's time with the files' to tell which it must read again.
        let written = SystemTime::now() - Duration::from_secs(100);
        let file = std::fs::File::options().write(true).open(&index).unwrap();
        file.set_modified(written).unwrap();
        let before = std::fs::metadata(&index).unwrap();

        let err = fx
            .ws
            .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"))
            .unwrap_err();
        assert!(
            matches!(err, GitError::Command { .. }),
            "expected Command error"
        );
        assert_eq!(git(wt, &["rev-parse", "HEAD"]), head, "nothing committed");
        assert_eq!(git(&fx.repo, &["rev-parse", "main"]), main);
        assert_eq!(git(wt, &["ls-files", "--stage"]), staged);
        assert_eq!(git(wt, &["show", ":a.txt"]), "staged");
        let after = std::fs::metadata(&index).unwrap();
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
        assert_eq!(after.permissions().mode(), 0o100_640);

        let refs = git(&fx.repo, &["for-each-ref"]);
        let err = fx.ws.snapshot(wt).unwrap_err();
        assert!(
            matches!(err, GitError::Command { .. }),
            "expected Command error"
        );
        assert_eq!(git(&fx.repo, &["for-each-ref"]), refs, "no snapshot kept");
        assert_eq!(git(wt, &["ls-files", "--stage"]), staged);
        assert_eq!(git(wt, &["show", ":a.txt"]), "staged");

        // No index at all: there is none afterwards either.
        std::fs::remove_file(&index).unwrap();
        fx.ws
            .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"))
            .unwrap_err();
        assert!(!index.exists());
        assert_eq!(git(wt, &["rev-parse", "HEAD"]), head);
        std::fs::set_permissions(&locked, PermissionsExt::from_mode(0o644)).unwrap();
    }
}

/// The same when staging works and the commit itself fails, and before the first commit.
#[test]
fn a_failed_commit_puts_the_index_back() {
    let fx = Fx::new();
    let rec = fx.worktree();
    let wt = &rec.worktree_path;
    std::fs::write(wt.join("a.txt"), "staged\n").unwrap();
    git(wt, &["add", "a.txt"]);
    std::fs::write(wt.join("a.txt"), "on disk\n").unwrap();
    std::fs::write(wt.join("new.txt"), "n\n").unwrap();
    let staged = git(wt, &["ls-files", "--stage"]);
    let head = git(wt, &["rev-parse", "HEAD"]);
    // Another git holds the branch: the commit can't move it.
    let branch = rec.branch.as_deref().unwrap();
    let lock = fx.repo.join(".git").join(format!("{branch}.lock"));
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    std::fs::write(&lock, "").unwrap();

    fx.ws
        .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"))
        .unwrap_err();
    assert_eq!(git(wt, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(wt, &["ls-files", "--stage"]), staged);
    // The index still tells that the file on disk differs, and is free to use.
    assert_eq!(git(wt, &["diff", "--name-only"]), "a.txt");
    std::fs::remove_file(&lock).unwrap();
    git(wt, &["add", "-A"]);
}

/// Every command the runner starts that would look inside, even one that asks for it.
#[test]
fn no_runner_command_enters_a_nested_repository() {
    let fx = Fx::new();
    let armed = fx.arm(&fx.repo);
    let system = Git::system().unwrap();
    for args in [
        &["diff", "--raw"][..],
        &["diff", "--ignore-submodules=none", "HEAD", "--"],
        &["status", "--porcelain"],
        &["status", "--porcelain", "--ignore-submodules=untracked"],
        &["diff-files", "--raw"],
        &[
            "-c",
            "core.quotepath=off",
            "diff-index",
            "--raw",
            "HEAD",
            "--",
        ],
    ] {
        system.cmd(&fx.repo).args(args).run().unwrap();
        armed.assert_never_ran(&args.join(" "), &fx.repo);
        let bounded = system.cmd(&fx.repo).args(args);
        bounded.run_allow_fail_bounded(4096).unwrap();
        armed.assert_never_ran(&args.join(" "), &fx.repo);
    }
    tamma_git::secret_guard::check_staged(&system, &fx.repo, true).unwrap();
    armed.assert_never_ran("check_staged", &fx.repo);
}

/// Landing in the person's own checkout: an edit inside a nested repository stops it, a clean
/// one does not, and neither runs the nested repository's filter.
#[test]
fn landing_never_enters_the_root_checkouts_nested_repository() {
    let fx = Fx::new();
    let armed = fx.arm(&fx.repo);
    let rec = fx.worktree();
    let wt = &rec.worktree_path;
    std::fs::write(wt.join("a.txt"), "b\n").unwrap();
    git(wt, &["commit", "-q", "--no-verify", "-a", "-m", "work"]);
    let new = git(wt, &["rev-parse", "HEAD"]);
    let before = git(&fx.repo, &["rev-parse", "main"]);

    let tracked = armed.nested.join("v.x");
    std::fs::write(&tracked, "edited\n").unwrap();
    let blocked = fx.ws.land_local_into_root(&fx.repo, "main", &new);
    assert!(!armed.ran.exists());
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]), before, "{blocked:?}");

    std::fs::write(&tracked, "v\n").unwrap();
    let landed = fx.ws.land_local_into_root(&fx.repo, "main", &new);
    armed.assert_never_ran("land_local_into_root", &fx.repo);
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]), new, "{landed:?}");
}

/// `merge.autostash` in the repository's own settings makes a merge stash first, and stashing
/// looks into nested repositories.
#[test]
fn a_merge_back_and_a_landing_never_stash_for_the_repositorys_settings() {
    let fx = Fx::new();
    git(&fx.repo, &["config", "merge.autostash", "true"]);
    let parent = fx.worktree();
    let child = fx.worktree_for("child");
    let armed = fx.arm(&parent.worktree_path);
    std::fs::write(child.worktree_path.join("c.txt"), "c\n").unwrap();
    fx.ws
        .merge_back(&child.worktree_id, &parent.worktree_path, None)
        .unwrap();
    armed.assert_never_ran("merge_back", &parent.worktree_path);
    assert!(parent.worktree_path.join("c.txt").exists());

    let armed = fx.arm(&fx.repo);
    let wt = &child.worktree_path;
    git(wt, &["merge", "-q", "--no-edit", "main"]);
    let work = git(wt, &["rev-parse", "HEAD"]);
    let (_, root) = fx.ws.land_local_into_root(&fx.repo, "main", &work).unwrap();
    armed.assert_never_ran("land_local_into_root", &fx.repo);
    assert_eq!(root, Some(RootUpdate::FastForwarded));
}

/// The same for merges into the checkout's own branch. Over uncommitted changes git stashes
/// for a real merge even with `--no-autostash`, so that one is refused before it starts.
#[test]
fn a_merge_never_stashes_for_the_repositorys_settings() {
    let fx = Fx::new();
    let bare = fx.root.join("origin.git");
    let path = bare.to_str().unwrap();
    git(&fx.root, &["init", "-q", "--bare", "-b", "main", path]);
    git(&fx.repo, &["remote", "add", "origin", path]);
    git(&fx.repo, &["config", "merge.autostash", "true"]);
    let rec = fx.worktree();
    let wt = &rec.worktree_path;
    let armed = fx.arm(wt);
    let commit = |name: &str| {
        std::fs::write(fx.repo.join(name), "i\n").unwrap();
        git(&fx.repo, &["add", "-A"]);
        git(&fx.repo, &["commit", "-q", "-m", name]);
    };
    commit("incoming.txt");
    let cp = fx.ws.checkpoint_begin(&rec.worktree_id, "r", "t1").unwrap();
    let integrate = |mode| fx.ws.integrate(&cp.checkpoint_id, "main", mode);
    let refused = |e: GitError| {
        let reason = e.to_string();
        assert!(
            reason.contains("commit the changes"),
            "expected dirty-checkout refusal message"
        );
        assert!(
            !reason.contains("\"n\""),
            "refusal message must not name the nested folder"
        );
    };
    let head = git(wt, &["rev-parse", "HEAD"]);

    std::fs::write(wt.join("a.txt"), "edited\n").unwrap();
    refused(integrate(IntegrationMode::Merge).unwrap_err());
    armed.assert_never_ran("integrate over edits", wt);
    assert_eq!(git(wt, &["rev-parse", "HEAD"]), head);
    // Control: git itself stashes, and that runs the filter.
    git(wt, &["merge", "-q", "--no-edit", "--no-autostash", "main"]);
    assert!(
        armed.ran.exists(),
        "git no longer stashes: the check can go"
    );
    std::fs::remove_file(&armed.ran).unwrap();
    git(wt, &["update-ref", "HEAD", &head]);
    git(wt, &["reset", "-q", "--hard"]);
    let armed = Armed::new(&armed.nested, armed.ran.clone());

    // Without edits it merges.
    integrate(IntegrationMode::Merge).unwrap();
    armed.assert_never_ran("integrate", wt);
    assert!(wt.join("incoming.txt").exists());

    // The same from `origin`.
    commit("later.txt");
    git(&fx.repo, &["push", "-q", "origin", "main"]);
    std::fs::write(wt.join("a.txt"), "edited\n").unwrap();
    refused(
        fx.ws
            .sync_branch(&rec.worktree_id, tamma_git::LandsOn::LocalBranch)
            .unwrap_err(),
    );
    armed.assert_never_ran("sync_branch over edits", wt);
    git(wt, &["checkout", "-q", "a.txt"]);
    fx.ws
        .sync_branch(&rec.worktree_id, tamma_git::LandsOn::LocalBranch)
        .unwrap();
    armed.assert_never_ran("sync_branch", wt);
    assert!(wt.join("later.txt").exists());
}

/// Only a nested repository whose own settings name a program blocks a merge over edits, one
/// nested deeper or a file-system monitor included. A fast-forward is never refused, and never
/// stashes for the repository's `merge.autostash`.
#[test]
fn a_merge_over_edits_is_refused_only_for_a_nested_repositorys_programs() {
    let fx = Fx::new();
    git(&fx.repo, &["config", "merge.autostash", "true"]);
    let rec = fx.worktree();
    let wt = &rec.worktree_path;
    let nested = add_nested(wt);
    let deep = add_nested(&nested);
    git(wt, &["add", "n"]);
    git(wt, &["commit", "-q", "--no-verify", "-m", "n moved"]);
    let cp = fx.ws.checkpoint_begin(&rec.worktree_id, "r", "t1").unwrap();
    let merge = |name: &str| {
        std::fs::write(fx.repo.join(name), "i\n").unwrap();
        git(&fx.repo, &["add", "-A"]);
        git(&fx.repo, &["commit", "-q", "-m", name]);
        std::fs::write(wt.join("a.txt"), "edited\n").unwrap();
        fx.ws
            .integrate(&cp.checkpoint_id, "main", IntegrationMode::Merge)
            .map(|_| assert!(wt.join(name).exists()))
    };
    merge("one").unwrap();
    assert_eq!(std::fs::read(wt.join("a.txt")).unwrap(), b"edited\n");
    // Nothing to merge, so nothing is stashed.
    git(&nested, &["config", "core.fsmonitor", "cat"]);
    fx.ws
        .integrate(&cp.checkpoint_id, "main", IntegrationMode::Merge)
        .unwrap();
    git(&nested, &["config", "--unset", "core.fsmonitor"]);

    for (file, at, key, value) in [
        ("f1", &nested, "core.fsmonitor", "cat"),
        ("f2", &deep, "filter.own.clean", "cat"),
        ("f3", &deep, "core.fsmonitor", "cat"),
        ("f4", &nested, "remote.origin.promisor", "true"),
    ] {
        git(at, &["config", key, value]);
        assert!(merge(file).is_err(), "{file}: {key}");
        git(at, &["config", "--unset", key]);
    }
    merge("two").unwrap();

    // A fast-forward: the branch is behind `main`.
    let behind = fx.worktree_for("behind");
    let armed = fx.arm(&behind.worktree_path);
    let tip = git(&behind.worktree_path, &["rev-parse", "HEAD"]);
    git(&fx.repo, &["merge", "-q", "--ff-only", &tip]);
    std::fs::write(fx.repo.join("three"), "i\n").unwrap();
    git(&fx.repo, &["add", "three"]);
    git(&fx.repo, &["commit", "-q", "-m", "three"]);
    std::fs::write(behind.worktree_path.join("a.txt"), "edited\n").unwrap();
    let cp = fx
        .ws
        .checkpoint_begin(&behind.worktree_id, "r", "t1")
        .unwrap();
    fx.ws
        .integrate(&cp.checkpoint_id, "main", IntegrationMode::Merge)
        .unwrap();
    armed.assert_never_ran("a fast-forward over edits", &behind.worktree_path);
    assert!(behind.worktree_path.join("three").exists());
    std::fs::write(fx.repo.join("four"), "i\n").unwrap();
    git(&fx.repo, &["add", "four"]);
    git(&fx.repo, &["commit", "-q", "-m", "four"]);
    fx.ws
        .sync_branch(&behind.worktree_id, tamma_git::LandsOn::LocalBranch)
        .unwrap();
    armed.assert_never_ran("sync_branch over edits", &behind.worktree_path);
    assert!(behind.worktree_path.join("four").exists());
}
