//! `project.git_init`: a project folder without Git becomes a repository only when the person
//! asks, and its Git features follow at once. Only the registered folder itself: never one
//! inside a repository, the home folder or Tamma's data, and an existing `.git` is untouched.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::PathBuf;

use common::{err_code, ok, Fx};
use serde_json::json;

/// A visible temporary folder (tempfile's default `.tmp…` name is a hidden folder).
fn visible() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new()
        .prefix("tamma-test")
        .tempdir()
        .unwrap();
    let real = tamma_core::paths::canonicalize(dir.path()).unwrap();
    (dir, real)
}

fn add(t: &tamma_threads::Threads, path: &std::path::Path) -> String {
    let added = ok(t, "project.add", json!({"path": path.to_string_lossy()}));
    added["project_id"].as_str().unwrap().to_owned()
}

#[test]
fn a_project_without_git_becomes_a_repository_and_reports_git() {
    let fx = Fx::new();
    let t = fx.threads();
    let (_keep, root) = visible();
    let plain = root.join("notes");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("todo.txt"), "x").unwrap();
    let added = ok(&t, "project.add", json!({"path": plain.to_string_lossy()}));
    assert_eq!(added["git"], false);
    let id = added["project_id"].as_str().unwrap().to_owned();
    let registered = fx.events_of("PROJECT.REGISTRATION.RECORDED");
    assert_eq!(registered.last().unwrap()["git"], false);
    let status = ok(&t, "project.git_status", json!({"project_id": id}));
    assert_eq!(status["git"], false);
    assert!(status["branch"].is_null());

    let made = ok(&t, "project.git_init", json!({"project_id": id}));
    assert_eq!(made["git"], true);
    assert!(made["branch"].is_string(), "{made}");
    assert!(plain.join(".git").is_dir());
    // Only the repository: the person's file is as it was, and nothing is committed.
    assert_eq!(
        std::fs::read_to_string(plain.join("todo.txt")).unwrap(),
        "x"
    );
    assert!(!plain.join("README.md").exists());

    // The project reports Git now, without being added again.
    let status = ok(&t, "project.git_status", json!({"project_id": id}));
    assert_eq!(status["git"], true);
    assert_eq!(status["branch"], made["branch"]);
    let inits = fx.events_of("PROJECT.GIT.INITIALIZED");
    assert_eq!(inits.len(), 1);
    assert_eq!(inits[0]["projectId"], id.as_str());
    assert_eq!(inits[0]["action"], "git.init");
    let last = fx.events_of("PROJECT.REGISTRATION.RECORDED");
    let last = last.last().unwrap();
    assert_eq!(last["projectId"], id.as_str());
    assert_eq!(last["git"], true);
    assert_eq!(last["branch"], made["branch"]);
    // No path in either event.
    for e in [&inits[0], last] {
        assert!(!e.to_string().contains(&*root.to_string_lossy()), "{e}");
    }
    // Asking again leaves the repository alone.
    assert_eq!(
        err_code(&t, "project.git_init", json!({"project_id": id})),
        "PROJECT.ALREADY_GIT"
    );
    assert_eq!(fx.events_of("PROJECT.GIT.INITIALIZED").len(), 1);
    // A project that already had Git: refused, its `.git` untouched.
    let repo_id = add(&t, &fx.repo);
    let head = std::fs::read_to_string(fx.repo.join(".git/HEAD")).unwrap();
    assert_eq!(
        err_code(&t, "project.git_init", json!({"project_id": repo_id})),
        "PROJECT.ALREADY_GIT"
    );
    assert_eq!(
        std::fs::read_to_string(fx.repo.join(".git/HEAD")).unwrap(),
        head
    );
    // Only `project_id`, and only a registered project.
    assert_eq!(
        err_code(
            &t,
            "project.git_init",
            json!({"project_id": id, "path": "/tmp"})
        ),
        "none"
    );
    assert!(t
        .call("project.git_init", "test", json!({"project_id": "nope"}))
        .is_err());
}

#[test]
fn refuses_a_folder_inside_a_repository_and_a_moved_folder() {
    let fx = Fx::new();
    let t = fx.threads();
    let (_keep, root) = visible();
    let outer = root.join("outer");
    let inner = outer.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    let id = add(&t, &inner);
    // The folder above became a repository after the project was added.
    common::git(&outer, &["init", "-q"]);
    assert_eq!(
        err_code(&t, "project.git_init", json!({"project_id": id})),
        "PROJECT.INSIDE_REPOSITORY"
    );
    assert!(!inner.join(".git").exists());
    // And a subfolder of it, deeper down.
    let deeper_parent = root.join("deep");
    let deeper = deeper_parent.join("a/b");
    std::fs::create_dir_all(&deeper).unwrap();
    let deep_id = add(&t, &deeper);
    common::git(&deeper_parent, &["init", "-q"]);
    assert_eq!(
        err_code(&t, "project.git_init", json!({"project_id": deep_id})),
        "PROJECT.INSIDE_REPOSITORY"
    );
    assert!(!deeper.join(".git").exists());

    // A registered folder that is gone (or replaced by a link) is refused.
    let gone = root.join("gone");
    std::fs::create_dir_all(&gone).unwrap();
    let gone_id = add(&t, &gone);
    std::fs::remove_dir(&gone).unwrap();
    assert_eq!(
        err_code(&t, "project.git_init", json!({"project_id": gone_id})),
        "PROJECT.FOLDER_REFUSED"
    );
    #[cfg(unix)]
    {
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &gone).unwrap();
        assert_eq!(
            err_code(&t, "project.git_init", json!({"project_id": gone_id})),
            "PROJECT.FOLDER_REFUSED"
        );
        assert!(!elsewhere.join(".git").exists());
    }
    assert!(fx.events_of("PROJECT.GIT.INITIALIZED").is_empty());
}

#[test]
fn refuses_the_home_folder_and_tammas_data_folder() {
    let fx = Fx::new();
    let t = fx.threads();
    let (_keep, root) = visible();

    // Tamma's data folder: a project registered before, seen by a runtime whose data
    // folder it is now.
    let data = root.join("tamma-data");
    let inside = data.join("projects");
    std::fs::create_dir_all(&inside).unwrap();
    let data_id = add(&t, &inside);
    drop(t);
    let mut cfg = fx.config();
    cfg.global_dir = Some(data.clone());
    let t2 = tamma_threads::Threads::open(cfg, fx.sink()).unwrap();
    assert_eq!(
        err_code(&t2, "project.git_init", json!({"project_id": data_id})),
        "PROJECT.FOLDER_REFUSED"
    );
    assert!(!inside.join(".git").exists());

    // The home folder (and a folder above it).
    let home = root.join("person");
    std::fs::create_dir_all(&home).unwrap();
    let home_id = add(&t2, &home);
    let saved = std::env::var_os("HOME");
    std::env::set_var("HOME", &home);
    let refused = err_code(&t2, "project.git_init", json!({"project_id": home_id}));
    match saved {
        Some(h) => std::env::set_var("HOME", h),
        None => std::env::remove_var("HOME"),
    }
    assert_eq!(refused, "PROJECT.FOLDER_REFUSED");
    assert!(!home.join(".git").exists());
    assert!(fx.events_of("PROJECT.GIT.INITIALIZED").is_empty());
}

#[test]
fn refuses_a_hidden_folder_a_drive_root_a_bare_repository_and_a_dot_git_file() {
    let fx = Fx::new();
    let t = fx.threads();
    let (_keep, root) = visible();

    // A hidden folder: registered while it was a repository, its `.git` gone since.
    let hidden = root.join(".private").join("app");
    std::fs::create_dir_all(&hidden).unwrap();
    common::git(&hidden, &["init", "-q"]);
    let hidden_id = add(&t, &hidden);
    std::fs::remove_dir_all(hidden.join(".git")).unwrap();
    assert_eq!(
        err_code(&t, "project.git_init", json!({"project_id": hidden_id})),
        "PROJECT.FOLDER_REFUSED"
    );
    assert!(!hidden.join(".git").exists());

    // The top of a drive (a registration Tamma would never make, written straight in).
    let drive = root.ancestors().last().unwrap().to_path_buf();
    let db = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute(
        "INSERT INTO projects (id, name, path) VALUES ('p-drive', 'drive', ?1)",
        [drive.to_string_lossy()],
    )
    .unwrap();
    assert_eq!(
        err_code(&t, "project.git_init", json!({"project_id": "p-drive"})),
        "PROJECT.FOLDER_REFUSED"
    );

    // A bare repository made in a registered plain folder: already Git, left as it is.
    let bare = root.join("bare");
    std::fs::create_dir_all(&bare).unwrap();
    let bare_id = add(&t, &bare);
    common::git(&bare, &["init", "-q", "--bare"]);
    assert_eq!(
        err_code(&t, "project.git_init", json!({"project_id": bare_id})),
        "PROJECT.ALREADY_GIT"
    );
    assert!(!bare.join(".git").exists());

    // A `.git` file (a linked worktree's): already Git, never touched.
    let linked = root.join("linked");
    std::fs::create_dir_all(&linked).unwrap();
    let linked_id = add(&t, &linked);
    std::fs::write(linked.join(".git"), "gitdir: /nowhere/at/all\n").unwrap();
    assert_eq!(
        err_code(&t, "project.git_init", json!({"project_id": linked_id})),
        "PROJECT.ALREADY_GIT"
    );
    assert_eq!(
        std::fs::read_to_string(linked.join(".git")).unwrap(),
        "gitdir: /nowhere/at/all\n"
    );
    // And a `.git` link to a folder elsewhere.
    #[cfg(unix)]
    {
        let pointed = root.join("pointed");
        let target = root.join("target");
        std::fs::create_dir_all(&pointed).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let pointed_id = add(&t, &pointed);
        std::os::unix::fs::symlink(&target, pointed.join(".git")).unwrap();
        assert_eq!(
            err_code(&t, "project.git_init", json!({"project_id": pointed_id})),
            "PROJECT.ALREADY_GIT"
        );
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    }
    assert!(fx.events_of("PROJECT.GIT.INITIALIZED").is_empty());
}
