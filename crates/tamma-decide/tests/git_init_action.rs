//! `git.init`: making a folder a Git repository when the person asks. Its level lives in one
//! place, the matrix entry; the shell form `git init` reaches it only through the command map,
//! in the run's own folder, and every other shape of `git init` stays at 85 or above.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use tamma_decide::matrix::command_map_fixtures::everyday_fixture_map;
use tamma_decide::matrix::{
    check_shell_command, effective_level, shipped_matrix, CommandMap, LevelSource, MatchContext,
};

/// A plain run folder (no repository yet) inside a project, with a home and Tamma's data.
fn folders() -> (tempfile::TempDir, PathBuf, MatchContext) {
    let tmp = tempfile::Builder::new().prefix("gi").tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let home = base.join("home");
    let state = base.join("tamma-state");
    let project = base.join("work").join("app");
    for dir in [&home, &state, &project, &project.join("sub")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let ctx = MatchContext::for_run(&project)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&project)
        .with_home_dir(&home)
        .with_state_root(&state)
        .with_log_fallbacks(false);
    (tmp, project, ctx)
}

#[test]
fn git_init_is_one_matrix_action_at_level_25() {
    let m = shipped_matrix();
    let action = m
        .action_by_id("git.init")
        .expect("git.init is in the matrix");
    assert_eq!(action.level, 25);
    assert_eq!(
        effective_level("git.init"),
        Some((25, LevelSource::Shipped))
    );
    // The orchestrator's tool key reaches the same action (and so the same level).
    assert_eq!(m.canonical_action_id("tool:git.init"), Some("git.init"));
    assert!(
        action.command_map,
        "the shell form goes through the command map"
    );
}

#[test]
fn plain_git_init_in_the_run_folder_maps_to_git_init() {
    let (_tmp, _project, ctx) = folders();
    let matrix = shipped_matrix();
    let map = everyday_fixture_map(matrix);
    let level = matrix.action_by_id("git.init").unwrap().level;
    for cmd in ["git init", "git init -q", "git init --quiet"] {
        let res = check_shell_command(matrix, &map, &ctx, cmd);
        assert_eq!(
            (
                res.classification.action_id.as_str(),
                res.classification.level
            ),
            ("git.init", level),
            "{cmd:?}"
        );
        assert_eq!(res.matched_form_id.as_deref(), Some("git.init"), "{cmd:?}");
    }
}

#[test]
fn other_shapes_of_git_init_stay_at_85_or_above() {
    let (_tmp, _project, ctx) = folders();
    let matrix = shipped_matrix();
    let map = everyday_fixture_map(matrix);
    for cmd in [
        // Somewhere other than the run's own folder.
        "git init ..",
        "git init /tmp/elsewhere",
        "git init sub",
        "git init -- sub",
        "cd .. && git init",
        "cd ~ && git init",
        "cd / && git init",
        // A template can install hooks; a separate git dir or a bare repository lands elsewhere.
        "git init --template=/tmp/hooks",
        "git init --template /tmp/hooks",
        "git init --separate-git-dir=../g",
        "git init --bare",
        "git init --shared=all",
        "git -c init.templateDir=/tmp/hooks init",
        "git -C .. init",
        "GIT_TEMPLATE_DIR=/tmp/hooks git init",
        // A folder inside the run (its `.git` included), by `-C` or `cd`.
        "git -C sub init",
        "git -C .git init",
        "git -C . init",
        "git --git-dir=.git init",
        "git --work-tree=. init",
        "cd sub && git init",
        "cd .git && git init",
        "env -C sub git init",
    ] {
        let res = check_shell_command(matrix, &map, &ctx, cmd);
        assert!(
            res.classification.level >= 85,
            "{cmd:?} got {} ({})",
            res.classification.action_id,
            res.classification.level
        );
    }
}

#[test]
fn git_init_where_a_repository_already_is_stays_at_85_or_above() {
    let (_tmp, project, ctx) = folders();
    std::fs::create_dir_all(project.join(".git")).unwrap();
    let matrix = shipped_matrix();
    let map = everyday_fixture_map(matrix);
    for cmd in ["git init", "git init -q"] {
        let res = check_shell_command(matrix, &map, &ctx, cmd);
        assert!(
            res.classification.level >= 85,
            "{cmd:?} got {} ({})",
            res.classification.action_id,
            res.classification.level
        );
    }
}

#[test]
fn without_a_command_map_git_init_is_a_known_shell_command_not_a_missing_action() {
    // Production ships no command map until a signed one arrives: `git init` is then the
    // generic shell action (asks at the default dial), never an unknown action.
    let (_tmp, _project, ctx) = folders();
    let res = check_shell_command(shipped_matrix(), CommandMap::empty_ref(), &ctx, "git init");
    assert_eq!(res.classification.action_id, "shell.run");
    assert_eq!(res.classification.level, 85);
}
