//! `git init` for a person's folder ignores their global and system config (a `core.bare` or
//! template there can't change what is made) but starts on their `init.defaultBranch` when it
//! is a plain branch name. Its own test binary: it sets process-wide git variables.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use tamma_git::init::{head_branch, init_repository};
use tamma_git::Git;

#[test]
fn global_config_cannot_change_the_repository_but_names_its_first_branch() {
    let git = Git::system().unwrap();
    let tmp = tempfile::Builder::new().prefix("tgi").tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let template = base.join("template");
    std::fs::create_dir_all(template.join("hooks")).unwrap();
    std::fs::write(template.join("hooks/post-checkout"), "#!/bin/sh\n").unwrap();
    let global = base.join("gitconfig");
    let write_global = |branch: &str| {
        std::fs::write(
            &global,
            format!(
                "[init]\n\tdefaultBranch = {branch}\n\ttemplateDir = {}\n[core]\n\tbare = true\n\tsharedRepository = world\n",
                // A backslash starts an escape in a git config file; git takes `/` on Windows.
                template.display().to_string().replace('\\', "/")
            ),
        )
        .unwrap();
    };
    std::env::set_var("GIT_CONFIG_GLOBAL", &global);
    std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    std::env::set_var("GIT_EXEC_PATH", base.join("nowhere"));

    write_global("trunk");
    let app = base.join("app");
    std::fs::create_dir_all(&app).unwrap();
    init_repository(&git, &app).unwrap();
    // A working repository with `.git`, not a bare one, and no hook from the template.
    assert!(app.join(".git/HEAD").is_file());
    assert!(!app.join("HEAD").exists());
    assert!(!app.join(".git/hooks/post-checkout").exists());
    let bare = std::fs::read_to_string(app.join(".git/config")).unwrap();
    assert!(bare.contains("bare = false"), "{bare}");
    assert!(!bare.contains("sharedrepository"), "{bare}");
    assert_eq!(head_branch(&git, &app).as_deref(), Some("trunk"));

    // A branch name that isn't plain: `main`.
    write_global("-x..bad");
    let other = base.join("other");
    std::fs::create_dir_all(&other).unwrap();
    init_repository(&git, &other).unwrap();
    assert_eq!(head_branch(&git, &other).as_deref(), Some("main"));
}
