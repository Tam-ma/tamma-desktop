use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};
use tamma_git::{hook_setup, hygiene, Git};

// Keep real Git for every operation except the particular subprocess result under test.
fn git_driver(fx: &Fx) -> Git {
    let real = Git::system().unwrap();
    symlink(real.binary(), fx.base.join("git")).unwrap();
    let driver = fx.base.join("fixture-git");
    std::fs::write(
        &driver,
        r#"#!/bin/sh
dir=${0%/*}
mode=
if test -f "$dir/mode"; then IFS= read -r mode < "$dir/mode"; fi
case "$mode: $* " in
    rollback:*' commit -q --cleanup=strip '*) "$dir/git" "$@" || exit 2; "$dir/git" rev-parse HEAD > "$dir/committed"; exit 1 ;;
    empty_commit:*' commit -q --cleanup=strip '*) exit 0 ;;
    sync:*' merge '*) "$dir/git" "$@" || exit 2; touch "$dir/merged"; exit 0 ;;
    sync:*' rev-parse --verify --quiet HEAD^{commit} '*) test ! -f "$dir/merged" || exit 1 ;;
esac
exec "$dir/git" "$@"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&driver, std::fs::Permissions::from_mode(0o700)).unwrap();
    // Linux refuses to exec a file that some process holds open for writing (ETXTBSY). A
    // child another test thread forks while `fs::write` above is still open inherits that
    // descriptor until the child's own exec, so the first exec of the new script can briefly
    // fail. Wait out that window instead of failing the test. `with_binary` keeps only the
    // message, so match the errno (26 = ETXTBSY), which does not depend on the locale.
    let mut tries = 0;
    loop {
        match Git::with_binary(driver.clone()) {
            Err(e) if tries < 50 && e.to_string().contains("os error 26") => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            other => break other.unwrap(),
        }
    }
}

#[test]
fn failed_child_commit_after_ref_update_restores_both_index_and_branch() {
    let fx = Fx::new();
    let ws = Workspace::open_with(git_driver(&fx), fx.config()).unwrap();
    let rec = fx.create(&ws, "rollback", "main");
    write(&rec.worktree_path, "note", "local edit");
    write(&fx.base, "mode", "rollback\n");
    let err = ws
        .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"))
        .unwrap_err();
    assert!(matches!(err, GitError::Conflict(reason) if reason.contains("could not be committed")));
    let rolled_back = std::fs::read_to_string(fx.base.join("committed")).unwrap();
    assert_ne!(rolled_back.trim(), rec.resolved_base_oid);
    assert_eq!(
        git(
            &rec.worktree_path,
            &["show", &format!("{}:note", rolled_back.trim())]
        ),
        "local edit"
    );
    for repo in [&fx.repo, &rec.worktree_path] {
        assert_eq!(git(repo, &["rev-parse", "HEAD"]), rec.resolved_base_oid);
    }
    assert_eq!(
        git(&rec.worktree_path, &["status", "--porcelain"]),
        "?? note"
    );
    assert_eq!(
        std::fs::read(rec.worktree_path.join("note")).unwrap(),
        b"local edit"
    );
}

#[test]
fn sync_requires_a_readable_head_before_publishing_the_new_generation() {
    let fx = Fx::new();
    let ws = Workspace::open_with(git_driver(&fx), fx.config()).unwrap();
    let rec = fx.create(&ws, "sync", "main");
    write(&fx.repo, "next", "main change");
    let advanced = commit_all(&fx.repo, "advance");
    write(&fx.base, "mode", "sync\n");
    let err = ws.sync_branch(&rec.worktree_id).unwrap_err();
    assert!(matches!(err, GitError::Conflict(reason) if reason.contains("lost HEAD")));
    assert_eq!(git(&rec.worktree_path, &["rev-parse", "HEAD"]), advanced);
    let persisted = fx.workspace().get(&rec.worktree_id).unwrap();
    assert_eq!(
        (persisted.head, persisted.generation),
        (rec.head, rec.generation)
    );
}

#[test]
fn commit_reporting_success_requires_an_object_and_proposals_consume_ignored_paths() {
    let fx = Fx::new();
    let driver = git_driver(&fx);
    let unborn = fx.base.join("unborn");
    std::fs::create_dir(&unborn).unwrap();
    git(&unborn, &["init", "--template=", "-b", "test"]);
    write(&fx.base, "mode", "empty_commit\n");
    let err = hygiene::commit_index(
        &driver,
        &unborn,
        "fixture",
        hygiene::Hooks::Off {
            empty_dir: &fx.base,
        },
    )
    .unwrap_err();
    assert!(matches!(err, GitError::NotFound(missing) if missing == "the new commit"));
    write(&fx.repo, "logs/old.log", "log");
    commit_all(&fx.repo, "track log");
    write(&fx.repo, ".gitignore", "logs/\n");
    // No fixture mode: `check-ignore` runs real Git with the environment hygiene gives it,
    // including the literal-pathspec setting every other hygiene call uses.
    std::fs::remove_file(fx.base.join("mode")).unwrap();
    let finding = hygiene::Finding {
        path: "logs/old.log".into(),
        category: hygiene::Category::Local,
        tracked: true,
    };
    let proposal = hygiene::propose(&driver, &fx.repo, &[finding]).unwrap();
    assert_eq!(proposal.untrack, ["logs/old.log"]);
    assert!(proposal.rules.is_empty());
}

#[test]
fn missing_tracked_setup_and_separate_original_hooks_are_compared() {
    let fx = Fx::new();
    write(&fx.repo, "package.json", "{}");
    commit_all(&fx.repo, "tracked setup");
    let other = fx.base.join("original");
    std::fs::create_dir(&other).unwrap();
    git(&other, &["init", "--template=", "-b", "main"]);
    for repo in [&fx.repo, &other] {
        write(repo, ".git/hooks/pre-commit", "#!/bin/sh\nexit 0\n");
        std::fs::set_permissions(
            repo.join(".git/hooks/pre-commit"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
    }
    let sys = Git::system().unwrap();
    let baseline = hook_setup::baseline(&sys, &fx.repo).unwrap();
    let previous = hook_setup::check(&sys, &fx.repo, Some(&baseline), None).unwrap();
    let hooks = hook_setup::check(&sys, &fx.repo, None, Some(&other)).unwrap();
    assert!(hooks.present);
    assert!(!hooks.changed.iter().any(|p| p.ends_with("pre-commit")));
    std::fs::remove_file(fx.repo.join("package.json")).unwrap();
    let missing = hook_setup::check(&sys, &fx.repo, Some(&baseline), None).unwrap();
    assert!(missing.changed.iter().any(|p| p == "package.json"));
    assert_ne!(previous.digest, missing.digest);
}
