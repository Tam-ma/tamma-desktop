//! The environment a launch records for the agent's shell
//! ([`crate::driver::TurnExecutionContext::record_inherited_env`]) reaches the live turn: its
//! approval checks take it in place of the policy's ([`LiveTurn::effective_policy`]), and the
//! shell session's folders are read with it ([`LiveTurn::shell_call_completed`]).
use super::*;
use tamma_decide::matrix::InheritedEnv;

/// A live turn in a fresh checkout whose policy holds `env`, and its execution context.
fn live_turn(env: InheritedEnv) -> (tempfile::TempDir, Arc<LiveTurn>, TurnExecutionContext) {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("sub")).unwrap();
    let registry = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let mut spec = serde_json::from_value::<TurnStartSpec>(
        json!({"workflow_id": "wf", "project_id": "p", "input": "check"}),
    )
    .unwrap()
    .turn_spec();
    spec.cwd = Some(tamma_core::paths::canonicalize(root.path()).unwrap());
    spec.approval_policy = crate::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: true,
        inherited_env: Some(env),
        ..Default::default()
    };
    let (live, exec) = registry
        .register(
            Arc::new(tamma_decide::RulesEngine),
            &spec,
            None,
            true,
            Duration::from_secs(1),
            None,
            None,
        )
        .unwrap();
    (root, live, exec)
}

/// The policy's environment holds until a launch records one; the recorded one then replaces it.
#[test]
fn a_recorded_environment_replaces_the_policys_for_the_approval_checks() {
    let (_root, live, exec) = live_turn(InheritedEnv::empty_known());
    assert!(!live
        .effective_policy(None, None)
        .shell_env()
        .may_be_set("T"));
    exec.record_inherited_env([("T", "/etc")]);
    let policy = live.effective_policy(None, None);
    assert!(matches!(policy, std::borrow::Cow::Owned(_)));
    assert!(policy.shell_env().may_be_set("T"));
    assert_eq!(
        policy.shell_env().candidates("T").unwrap().first().copied(),
        Some(Some(std::ffi::OsStr::new("/etc")))
    );
}

/// `cd sub && ls` moves the session into `sub` only while no `CDPATH` is inherited: with one, the
/// shell looks `sub` up there first, and the folder is then unknown.
#[test]
fn the_shell_sessions_folder_is_read_with_the_recorded_environment() {
    let folder_after = |record: bool| {
        let (root, live, exec) = live_turn(InheritedEnv::empty_known());
        if record {
            exec.record_inherited_env([("CDPATH", "/elsewhere")]);
        }
        let input = json!({"command": "cd sub && ls"});
        live.shell_call_started("c1", "Bash", &input);
        live.shell_call_completed("c1", false, Some(0));
        let pwd = live
            .shell_folders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pwd
            .clone();
        (tamma_core::paths::canonicalize(root.path()).unwrap(), pwd)
    };
    let (root, local) = folder_after(false);
    assert_eq!(local, Some(root.join("sub")));
    let (_, inherited) = folder_after(true);
    assert_eq!(inherited, None);
}
