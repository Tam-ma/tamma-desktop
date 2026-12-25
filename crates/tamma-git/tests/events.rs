#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use serde_json::json;
use tamma_git::{Landing, RootBlock, RootUpdate};

#[test]
fn every_blocked_root_update_names_the_reason_for_waiting() {
    use RootBlock::*;
    macro_rules! reasons {
        ($($reason:ident => ($code:literal, $phrase:literal)),+ $(,)?) => {
            for block in [$($reason),+] {
                let (code, phrase) = match block { $($reason => ($code, $phrase)),+ };
                let event = RootUpdate::Blocked(block).to_json();
                assert_eq!(event["fast_forwarded"], false);
                assert_eq!(event["blocked_by"], code);
                assert!(event["reason"].as_str().unwrap().contains(phrase), "{event}");
            }
        }
    }
    reasons! {
        CheckedOutElsewhere => ("checked_out_elsewhere", "another worktree"),
        NotOnBranch => ("not_on_branch", "target branch"),
        OperationInProgress => ("operation_in_progress", "in progress"),
        UncommittedChanges => ("uncommitted_changes", "uncommitted"),
        NestedChanges => ("uncommitted_changes", "nested"),
        NotFastForward => ("not_fast_forward", "moved on"),
        UntrackedInTheWay => ("untracked_in_the_way", "overwritten"),
        SubmoduleOrTypeChange => ("submodule_or_type_change", "submodule"),
        GitRefused => ("git_refused", "Git refused"),
        FilterSettings => ("filter_settings", "filter program"),
    }
    assert_eq!(
        RootUpdate::FastForwarded.to_json(),
        json!({"fast_forwarded":true})
    );
    for landing in [Landing::Merged, Landing::ReadyToMerge] {
        let code = match landing {
            Landing::Merged => "merged",
            Landing::ReadyToMerge => "ready_to_merge",
        };
        assert_eq!(landing.as_str(), code);
        assert_eq!(serde_json::to_value(landing).unwrap(), code);
    }
}

#[test]
fn repository_discovery_reports_the_client_action_for_plain_folders() {
    let temp = tempfile::tempdir().unwrap();
    let git = tamma_git::Git::system().unwrap();
    let err = tamma_git::RepoIdentity::discover(&git, temp.path()).unwrap_err();
    assert_eq!(err.code(), tamma_core::ErrorCode::InvalidParams);
    assert_eq!(err.stable_code(), Some("PROJECT.NOT_A_REPOSITORY"));
    assert!(err.is_client_facing());
    assert!(err.data().is_none());
    assert!(!temp.path().join(".git").exists());
}

#[test]
fn hook_and_hygiene_codes_match_their_protocol_values() {
    use tamma_git::hygiene::{CheckOutcome, Report};
    use tamma_git::secret_hook::{HookMode, Refusal, RemoveOutcome};
    // Expanding the same rows as a match makes a newly added variant a compile error.
    macro_rules! codes {
        ($ty:ident::$method:ident, $($variant:ident => $value:literal),+ $(,)?) => {
            for variant in [$($ty::$variant),+] {
                assert_eq!(variant.$method(), match variant { $($ty::$variant => $value),+ });
            }
        };
    }
    codes!(HookMode::as_str, Created => "created", Chained => "chained");
    codes!(RemoveOutcome::as_str, Deleted => "deleted", Cut => "cut", NothingToRemove => "nothing");
    codes!(Refusal::code, HooksPathHusky => "hooks-path-husky", HooksPath => "hooks-path",
        PreCommitFramework => "pre-commit-framework", Husky => "husky", Lefthook => "lefthook",
        NotShell => "not-shell", NotAFile => "not-a-file", NotExecutable => "not-executable",
        ManagedBlockChanged => "managed-block-changed", NotRepoTop => "not-repo-top",
        CliUnavailable => "cli-unavailable");
    codes!(CheckOutcome::as_str, Clean => "clean", GapsFound => "gaps-found",
        SecretStaged => "secret-staged", SecretTracked => "secret-tracked", Failed => "failed");
    let report = Report::failed();
    assert_eq!(report.outcome, CheckOutcome::Failed);
    assert_eq!(report.counts.total(), 0);
    assert_eq!(report.tracked_secret, 0);
}

#[test]
fn install_commands_match_each_ecosystems_manifest_and_runtime() {
    use tamma_git::deps::Ecosystem;
    macro_rules! ecosystems {
        ($($kind:ident => ($manifest:expr, $runtime:expr, $manager:expr, $scripts_only:literal)),+ $(,)?) => {
            for kind in [$(Ecosystem::$kind),+] {
                let (manifest, runtime, manager, scripts_only) = match kind {
                    $(Ecosystem::$kind => ($manifest, $runtime, $manager, $scripts_only)),+
                };
                assert_eq!(kind.manifest_file(), manifest);
                assert_eq!(kind.runtime_binary(), runtime);
                assert_eq!(kind.package_manager_binary(), manager);
                assert_eq!(kind.needs_worktree_deps(), manager.is_some());
                assert_eq!(kind.always_executes_project_code(), scripts_only);
                assert_eq!(kind.scripts_install_argv().as_ref().map(|v| v[0].as_str()), manager);
                assert_eq!(kind.locked_install_argv().as_ref().map(|v| v[0].as_str()), manager.filter(|_| !scripts_only));
                assert_eq!(serde_json::to_value(kind).unwrap(), kind.as_str());
            }
        };
    }
    ecosystems! {
        Npm => (Some("package.json"), Some("node"), Some("npm"), false),
        Pnpm => (Some("package.json"), Some("node"), Some("pnpm"), false),
        YarnClassic => (Some("package.json"), Some("node"), Some("yarn"), false),
        YarnBerry => (Some("package.json"), Some("node"), Some("yarn"), false),
        Bun => (Some("package.json"), Some("bun"), Some("bun"), false),
        Uv => (Some("pyproject.toml"), Some("python3"), Some("uv"), false),
        Poetry => (Some("pyproject.toml"), Some("python3"), Some("poetry"), true),
        Bundler => (Some("Gemfile"), Some("ruby"), Some("bundle"), true),
        Go => (Some("go.mod"), None, None, false),
        Cargo => (Some("Cargo.toml"), None, None, false),
        None => (None, None, None, false),
    }
}

#[test]
fn dependency_events_preserve_action_levels_and_provisioning_state() {
    use tamma_git::deps::{DepsAction, DepsMode, DepsOutcome, DepsRecord};
    for action in [
        DepsAction::Share,
        DepsAction::InstallLocked,
        DepsAction::InstallScripts,
        DepsAction::Change,
    ] {
        let (code, level) = match action {
            DepsAction::Share => ("deps.share", 10),
            DepsAction::InstallLocked => ("deps.install.locked", 50),
            DepsAction::InstallScripts => ("deps.install.scripts", 85),
            DepsAction::Change => ("deps.change", 85),
        };
        let record = DepsRecord {
            action_id: Some(action.action_id().into()),
            action_level: Some(action.level()),
            ..Default::default()
        };
        let event = serde_json::to_value(record.event_summary()).unwrap();
        assert_eq!(event["action_id"], code);
        assert_eq!(event["action_level"], level);
    }
    for mode in [
        DepsMode::Cloned,
        DepsMode::Linked,
        DepsMode::Installed,
        DepsMode::InstalledScripts,
        DepsMode::None,
    ] {
        for outcome in [
            DepsOutcome::Ready,
            DepsOutcome::NotNeeded,
            DepsOutcome::Pending,
            DepsOutcome::Failed,
            DepsOutcome::Skipped,
            DepsOutcome::NoLockfile,
            DepsOutcome::None,
        ] {
            let record = DepsRecord {
                mode,
                outcome,
                ..Default::default()
            };
            let event = serde_json::to_value(record.event_summary()).unwrap();
            assert_eq!(event["deps"], mode.as_str());
            assert_eq!(event["outcome"], outcome.as_str());
            assert_eq!(record.is_pending(), event["outcome"] == "pending");
        }
    }
}

#[test]
fn runner_reports_the_version_of_the_binary_it_uses() {
    let git = tamma_git::Git::system().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(
        git.version(),
        git.cmd(tmp.path()).arg("--version").run().unwrap().text()
    );
}

#[test]
fn keep_tracked_choices_use_a_stable_sha256_of_the_exact_path() {
    use tamma_git::hygiene::path_digest;
    assert_eq!(
        path_digest("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_ne!(path_digest("ABC"), path_digest("abc"));
}

#[test]
fn git_errors_keep_the_client_visibility_and_protocol_code_for_each_variant() {
    use tamma_core::ErrorCode;
    use tamma_git::{hygiene::Blocked, GitError, RestoreRefusal};

    let cases = [
        GitError::GitUnavailable("fixture".into()),
        GitError::Command {
            command: "status".into(),
            code: Some(1),
            stderr: "fixture".into(),
        },
        GitError::InvalidRef {
            reference: "fixture".into(),
            reason: "invalid".into(),
        },
        GitError::AmbiguousRef {
            reference: "topic".into(),
            candidates: vec!["refs/heads/topic".into(), "refs/tags/topic".into()],
        },
        GitError::InvalidWorkflowId(String::new()),
        GitError::InvalidId(String::new()),
        GitError::NotARepository {
            path: "folder".into(),
            reason: "plain folder".into(),
        },
        GitError::NotFound("run".into()),
        GitError::Conflict("stale".into()),
        GitError::Dirty {
            path: "folder".into(),
            nested: false,
        },
        GitError::ChangedSince,
        GitError::ParentNested(vec!["folder".into()]),
        GitError::Unstable,
        GitError::RestoreRefused(RestoreRefusal::Conflicted),
        GitError::UnsafePath("path".into()),
        GitError::SecretBlocked(Blocked {
            step_id: "hygiene-check",
            counts: Default::default(),
        }),
        GitError::Registry("registry".into()),
        GitError::FailPoint("after add"),
        GitError::Io(std::io::Error::other("fixture")),
        GitError::Json(serde_json::from_str::<u8>("").unwrap_err()),
    ];
    for error in cases {
        let (code, visible) = match &error {
            GitError::GitUnavailable(_)
            | GitError::Registry(_)
            | GitError::FailPoint(_)
            | GitError::Io(_)
            | GitError::Json(_) => (ErrorCode::Internal, false),
            GitError::Command { .. } => (ErrorCode::Internal, true),
            GitError::InvalidRef { .. }
            | GitError::AmbiguousRef { .. }
            | GitError::InvalidWorkflowId(_)
            | GitError::InvalidId(_)
            | GitError::NotARepository { .. }
            | GitError::UnsafePath(_) => (ErrorCode::InvalidParams, true),
            GitError::NotFound(_) => (ErrorCode::NotFound, true),
            GitError::Conflict(_)
            | GitError::RepositoryPrograms(_)
            | GitError::Dirty { .. }
            | GitError::ChangedSince
            | GitError::ParentNested(_)
            | GitError::Unstable
            | GitError::RestoreRefused(_)
            | GitError::SecretBlocked(_) => (ErrorCode::Conflict, true),
        };
        assert_eq!(error.code(), code);
        assert_eq!(error.is_client_facing(), visible);
        match error {
            GitError::AmbiguousRef { ref candidates, .. } => {
                assert_eq!(error.data(), Some(json!({"candidates":candidates})))
            }
            GitError::RestoreRefused(_) => {
                assert_eq!(error.data(), Some(json!({"reason":"conflicted"})))
            }
            GitError::SecretBlocked(_) => {
                assert_eq!(error.data().unwrap()["code"], error.stable_code().unwrap())
            }
            _ => assert!(error.data().is_none()),
        }
    }
}
