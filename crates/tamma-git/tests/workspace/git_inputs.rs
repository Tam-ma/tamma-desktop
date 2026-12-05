use super::*;

#[test]
fn bounded_git_output_accepts_stdin_and_identifies_the_written_object() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let (result, truncated) = ws
        .git()
        .cmd(&fx.repo)
        .args(["hash-object", "-w", "--stdin"])
        .stdin(b"fixture".to_vec())
        .run_allow_fail_bounded(128)
        .unwrap();
    assert!(result.success() && !truncated);
    assert_eq!(
        git(&fx.repo, &["cat-file", "blob", &result.text()]),
        "fixture"
    );
    assert!(matches!(
        tamma_git::Git::with_binary(fx.base.join("missing")),
        Err(GitError::GitUnavailable(_))
    ));
}

#[test]
fn legacy_hook_store_defaults_to_enabled_when_the_switch_is_absent() {
    use tamma_git::secret_hook::Store;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("legacy.json");
    std::fs::write(&file, r#"{"projects":{"sample":{"enabled":false}}}"#).unwrap();
    let store = Store::load(&file).unwrap();
    assert!(!store.effective("sample"));
    assert!(store.effective("new"));
    store.save(&file).unwrap();
    assert!(Store::load(&file).unwrap().enabled);
}

#[test]
fn push_preview_rejects_configurations_that_change_the_destination_or_refset() {
    use tamma_git::hygiene::push_target_for;
    let fx = Fx::new();
    let remote_head = with_origin_ahead(&fx);
    let ws = fx.workspace();
    let hooks = fx.base.join("empty-hooks");
    std::fs::create_dir(&hooks).unwrap();
    let preview = || push_target_for(ws.git(), &fx.repo, None, None, None, &hooks);
    for (key, value) in [
        ("remote.pushDefault", "elsewhere"),
        ("branch.main.pushRemote", "elsewhere"),
        ("push.default", "matching"),
        ("remote.origin.push", "main:other"),
        ("push.followTags", "true"),
        ("remote.origin.mirror", "true"),
        ("push.recurseSubmodules", "on-demand"),
    ] {
        git(&fx.repo, &["config", key, value]);
        assert!(matches!(preview(), Err(GitError::Conflict(_))), "{key}");
        git(&fx.repo, &["config", "--unset", key]);
    }
    git(&fx.repo, &["config", "push.recurseSubmodules", "no"]);
    let target = preview().unwrap();
    assert_eq!(target.remote, "origin");
    assert_eq!(target.dest, "refs/heads/main");
    assert_eq!(
        git(&fx.base.join("origin.git"), &["rev-parse", "main"]),
        remote_head
    );
}

#[cfg(unix)]
#[test]
fn invalid_git_output_reports_the_missing_repository_path_or_revision_count() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fx::new();
    let head = git(&fx.repo, &["rev-parse", "HEAD"]);
    let binary = fx.base.join("fixture-git");
    let reply = fx.base.join("stdout");
    std::fs::write(
        &binary,
        r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'git version 2.42.0'; else exec /bin/cat "${0%/*}/stdout"; fi
"#,
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let ws =
        Workspace::open_with(tamma_git::Git::with_binary(binary).unwrap(), fx.config()).unwrap();
    for (output, detail) in [
        ("1", "unexpected output: 1"),
        ("none 3", "invalid behind count: none"),
        ("2 many", "invalid ahead count: many"),
    ] {
        std::fs::write(&reply, output).unwrap();
        assert!(
            matches!(ws.ahead_behind(&fx.repo, &head), Err(GitError::Command{stderr, ..}) if stderr == detail)
        );
    }
    std::fs::write(&reply, "2 3").unwrap();
    assert_eq!(ws.ahead_behind(&fx.repo, &head).unwrap(), (3, 2));

    std::fs::write(&reply, "").unwrap();
    assert!(matches!(
        ws.git().cmd(&fx.repo).repository_identity(),
        Err(GitError::Conflict(_))
    ));
    let missing = fx.base.join("absent");
    let common = fx.repo.join(".git");
    for (git_dir, checkout) in [(&missing, &fx.repo), (&common, &missing)] {
        std::fs::write(
            &reply,
            format!("{}\n{}\n", git_dir.display(), checkout.display()),
        )
        .unwrap();
        assert!(
            matches!(RepoIdentity::discover(ws.git(), &fx.repo), Err(GitError::NotARepository {path, ..}) if path == fx.repo)
        );
    }
    assert!(
        matches!(RepoIdentity::discover(ws.git(), &missing), Err(GitError::NotARepository {path, ..}) if path == missing)
    );
    std::fs::remove_file(ws.git().binary()).unwrap();
    assert!(matches!(
        ws.git()
            .cmd(&fx.repo)
            .arg("status")
            .run_allow_fail_bounded(8),
        Err(GitError::GitUnavailable(_))
    ));
}

#[test]
fn untracking_an_already_ignored_file_needs_no_new_rule_and_keeps_other_candidates() {
    use tamma_git::hygiene::{commit_candidates, propose, Category, Finding};
    let fx = Fx::new();
    let ws = fx.workspace();
    write(&fx.repo, "old.log", "tracked");
    git(&fx.repo, &["add", "-f", "old.log"]);
    commit_all(&fx.repo, "track log before ignore");
    write(&fx.repo, ".gitignore", "*.log\n");
    git(&fx.repo, &["add", ".gitignore"]);
    write(&fx.repo, "notes.txt", "not staged");
    write(&fx.repo, "another.log", "ignored");
    let proposal = propose(
        ws.git(),
        &fx.repo,
        &[Finding {
            path: "old.log".into(),
            tracked: true,
            category: Category::Local,
        }],
    )
    .unwrap();
    assert!(proposal.rules.is_empty());
    assert_eq!(proposal.untrack, ["old.log"]);
    let changes = commit_candidates(ws.git(), &fx.repo).unwrap();
    let mut candidates: Vec<_> = changes.entries.iter().map(|e| e.path.as_str()).collect();
    candidates.sort();
    assert_eq!(candidates, [".gitignore", "notes.txt"]);
}

#[test]
fn a_local_filter_setting_changes_checkout_preflight_before_a_command_runs() {
    use tamma_git::repo_guard::{for_checks, own_filters};
    let fx = Fx::new();
    let ws = fx.workspace();
    assert!(!own_filters(ws.git(), &fx.repo).unwrap());
    git(&fx.repo, &["config", "filter.fixture.clean", "cat"]);
    assert!(own_filters(ws.git(), &fx.repo).unwrap());
    assert!(matches!(
        for_checks(ws.git(), &fx.repo, true),
        Err(GitError::Conflict(_))
    ));
    git(&fx.repo, &["config", "--unset", "filter.fixture.clean"]);
    assert!(for_checks(ws.git(), &fx.repo, true).is_ok());
}

#[test]
#[ignore = "BUG: a tracked file already ignored by a parent directory rule proposes a broader rule"]
fn ignoring_a_directory_does_not_propose_ignoring_logs_throughout_the_repository() {
    use tamma_git::hygiene::{propose, Category, Finding};
    let fx = Fx::new();
    let ws = fx.workspace();
    let path = "logs/old.log";
    write(&fx.repo, path, "tracked");
    git(&fx.repo, &["add", "-f", path]);
    write(&fx.repo, ".gitignore", "logs/\n");
    assert_eq!(git(&fx.repo, &["check-ignore", "--no-index", path]), path);
    let proposal = propose(
        ws.git(),
        &fx.repo,
        &[Finding {
            path: path.into(),
            category: Category::Local,
            tracked: true,
        }],
    )
    .unwrap();
    assert_eq!(proposal.untrack, [path]);
    assert_eq!(proposal.rules, Vec::<String>::new());
}
