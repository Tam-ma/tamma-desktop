//! Run the dependency installer against a local stand-in without changing another test's PATH.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tamma_core::spawn_retry::write_executable;
use tamma_git::{
    CheckoutMode, CreateRequest, DepsHooks, DepsMode, DepsOutcome, Git, SetupPlan, Workspace,
    WorkspaceConfig,
};

#[test]
fn install_results_persist_for_the_next_workspace_reader() {
    const ROOT: &str = "TAMMA_TEST_INSTALL_PROCESS_ROOT";
    if let Some(root) = std::env::var_os(ROOT) {
        check_results(Path::new(&root));
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let bin = root.join("tools");
    fs::create_dir(&bin).unwrap();
    let git = Git::system().unwrap();
    std::os::unix::fs::symlink(git.binary(), bin.join("git")).unwrap();
    let node = bin.join("node");
    write_executable(&node, "#!/bin/sh\nprintf 'v22.3.0\\n'\n").unwrap();
    let npm = bin.join("npm");
    write_executable(
        &npm,
        r#"#!/bin/sh
printf '%s\n' "$@" > install.args
read -r result < result || :
case "$result" in
  fail) exit 7 ;;
  drift) printf '\n' >> package-lock.json ;;
esac
"#,
    )
    .unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "install_results_persist_for_the_next_workspace_reader",
            "--nocapture",
        ])
        .env(ROOT, &root)
        .env_remove("HOME")
        .env("USERPROFILE", &root)
        .env("PATH", &bin)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn check_results(root: &Path) {
    let git = Git::system().unwrap();
    use tamma_git::deps::{Ecosystem, RuntimeProbe, SystemRuntimeProbe};
    let modules = root.join("node_modules");
    fs::create_dir(&modules).unwrap();
    fs::write(
        modules.join(".yarn-integrity"),
        r#"{"systemParams":"darwin-arm64-115"}"#,
    )
    .unwrap();
    let identity = SystemRuntimeProbe
        .checkout_runtime(root, Ecosystem::YarnClassic)
        .unwrap();
    assert_eq!(
        (identity.os.as_str(), identity.arch.as_str(), identity.major),
        ("macos", "aarch64", 22)
    );
    for (name, auto, expected) in [
        ("ok", true, DepsOutcome::Ready),
        ("fail", true, DepsOutcome::Failed),
        ("drift", true, DepsOutcome::Pending),
        ("manual", false, DepsOutcome::Ready),
        ("missing", false, DepsOutcome::Failed),
    ] {
        if name == "missing" {
            fs::remove_file(root.join("tools/npm")).unwrap();
        }
        let repo = root.join(name);
        fs::create_dir(&repo).unwrap();
        for args in [
            &["init", "--template=", "-b", "main"][..],
            &["config", "user.name", "Fixture"],
            &["config", "user.email", "fixture@example.invalid"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git.cmd(&repo).args(args).run().unwrap();
        }
        for (file, data) in [
            ("package.json", "{}"),
            (
                "package-lock.json",
                r#"{"lockfileVersion":3,"packages":{}}"#,
            ),
            ("result", name),
        ] {
            fs::write(repo.join(file), data).unwrap();
        }
        git.cmd(&repo).args(["add", "-A"]).run().unwrap();
        git.cmd(&repo)
            .args(["commit", "-m", "fixture"])
            .run()
            .unwrap();
        let config = WorkspaceConfig::new(root.join(format!("state-{name}")));
        let ws = Arc::new(Workspace::open(config.clone()).unwrap());
        let (tx, rx) = mpsc::channel();
        ws.set_setup_hooks(
            Arc::new(|_| SetupPlan::NoScript),
            Arc::new(move |rec, _| {
                if let Some(deps) = &rec.deps {
                    if deps.install_gen.is_none() {
                        let _ = tx.send(deps.outcome);
                    }
                }
            }),
        );
        ws.set_deps_hooks(DepsHooks {
            policy_allows: Some(Arc::new(move |_| auto)),
            ..Default::default()
        });
        let rec = ws
            .create(&CreateRequest {
                repo_path: repo,
                workflow_id: name.into(),
                base_ref: "main".into(),
                mode: CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap();
        if auto {
            assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), expected);
        } else {
            assert_eq!(rec.deps.as_ref().unwrap().outcome, DepsOutcome::Pending);
            assert_eq!(
                ws.run_deps_install(&rec.worktree_id).unwrap().outcome,
                expected
            );
        }
        let reopened = Workspace::open(config).unwrap();
        let stored = reopened.get(&rec.worktree_id).unwrap().deps.unwrap();
        assert_eq!(stored.outcome, expected);
        assert_eq!(
            stored.mode == DepsMode::Installed,
            expected == DepsOutcome::Ready
        );
        assert_eq!(
            stored.pending_reason.as_deref(),
            (expected == DepsOutcome::Pending).then_some("awaiting_approval")
        );
        let args = rec.worktree_path.join("install.args");
        if name == "missing" {
            assert!(!args.exists());
        } else {
            assert_eq!(fs::read_to_string(args).unwrap(), "ci\n--ignore-scripts\n");
        }
    }
}

#[test]
fn missing_system_git_is_reported_before_opening_a_repository() {
    const CHILD: &str = "TAMMA_TEST_GIT_MISSING_CHILD";
    if std::env::var_os(CHILD).is_some() {
        assert!(
            matches!(Git::system(), Err(tamma_git::GitError::GitUnavailable(reason)) if reason.contains("not found on PATH"))
        );
        return;
    }
    let empty = tempfile::tempdir().unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "missing_system_git_is_reported_before_opening_a_repository",
        ])
        .env("PATH", empty.path())
        .env(CHILD, "1")
        .status()
        .unwrap();
    assert!(status.success());
}

/// A project whose `package.json` declares dependencies gets them installed in the worktree with
/// its own lockfile and package manager (`npm ci`, scripts off), offline: `npm` here is a local
/// stand-in that writes `node_modules`. A `package.json` with no lockfile is reported as an npm
/// project, with `no_lockfile` when it declares dependencies and `not_needed` when it declares
/// none: never as ecosystem "none" (the tabby-currency run, v0.1.44).
#[test]
fn setup_installs_a_package_json_s_dependencies_with_its_lockfile() {
    const ROOT: &str = "TAMMA_TEST_INSTALL_DEPS_ROOT";
    if let Some(root) = std::env::var_os(ROOT) {
        check_dependency_installs(Path::new(&root));
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let bin = root.join("tools");
    fs::create_dir(&bin).unwrap();
    let git = Git::system().unwrap();
    std::os::unix::fs::symlink(git.binary(), bin.join("git")).unwrap();
    write_executable(&bin.join("node"), "#!/bin/sh\nprintf 'v22.3.0\\n'\n").unwrap();
    std::os::unix::fs::symlink("/bin/mkdir", bin.join("mkdir")).unwrap();
    write_executable(
        &bin.join("npm"),
        r#"#!/bin/sh
printf '%s\n' "$@" > install.args
mkdir -p node_modules/left-pad
printf '{"name":"left-pad","version":"1.3.0"}\n' > node_modules/left-pad/package.json
"#,
    )
    .unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "setup_installs_a_package_json_s_dependencies_with_its_lockfile",
            "--nocapture",
        ])
        .env(ROOT, &root)
        .env_remove("HOME")
        .env("USERPROFILE", &root)
        .env("PATH", &bin)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn check_dependency_installs(root: &Path) {
    use tamma_git::deps::Ecosystem;
    let git = Git::system().unwrap();
    let with_deps = r#"{"name":"tabby","private":true,"dependencies":{"left-pad":"1.3.0"}}"#;
    let lock = r#"{"name":"tabby","lockfileVersion":3,"packages":{"":{"name":"tabby","dependencies":{"left-pad":"1.3.0"}},"node_modules/left-pad":{"version":"1.3.0","resolved":"https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz"}}}"#;
    let no_deps =
        r#"{"name":"tabby","private":true,"scripts":{"deploy:local":"wrangler dev --local"}}"#;
    for (name, files, outcome, installed) in [
        (
            "locked",
            vec![("package.json", with_deps), ("package-lock.json", lock)],
            DepsOutcome::Ready,
            true,
        ),
        (
            "lockless",
            vec![("package.json", with_deps)],
            DepsOutcome::NoLockfile,
            false,
        ),
        (
            "nothing",
            vec![("package.json", no_deps)],
            DepsOutcome::NotNeeded,
            false,
        ),
    ] {
        let repo = root.join(name);
        fs::create_dir(&repo).unwrap();
        for args in [
            &["init", "--template=", "-b", "main"][..],
            &["config", "user.name", "Fixture"],
            &["config", "user.email", "fixture@example.invalid"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git.cmd(&repo).args(args).run().unwrap();
        }
        fs::write(repo.join(".gitignore"), "node_modules/\ninstall.args\n").unwrap();
        for (file, data) in files {
            fs::write(repo.join(file), data).unwrap();
        }
        git.cmd(&repo).args(["add", "-A"]).run().unwrap();
        git.cmd(&repo)
            .args(["commit", "-m", "fixture"])
            .run()
            .unwrap();
        let config = WorkspaceConfig::new(root.join(format!("state-{name}")));
        let ws = Arc::new(Workspace::open(config).unwrap());
        let (tx, rx) = mpsc::channel();
        ws.set_setup_hooks(
            Arc::new(|_| SetupPlan::NoScript),
            Arc::new(move |rec, _| {
                if let Some(deps) = &rec.deps {
                    if deps.install_gen.is_none() {
                        let _ = tx.send(deps.outcome);
                    }
                }
            }),
        );
        ws.set_deps_hooks(DepsHooks {
            policy_allows: Some(Arc::new(|_| true)),
            ..Default::default()
        });
        let rec = ws
            .create(&CreateRequest {
                repo_path: repo,
                workflow_id: name.into(),
                base_ref: "main".into(),
                mode: CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap();
        let got = if installed {
            rx.recv_timeout(Duration::from_secs(10)).unwrap()
        } else {
            rec.deps.as_ref().unwrap().outcome
        };
        assert_eq!(got, outcome, "{name}");
        let stored = ws.get(&rec.worktree_id).unwrap().deps.unwrap();
        let summary = serde_json::to_value(stored.event_summary()).unwrap();
        assert_eq!(summary["ecosystem"], Ecosystem::Npm.as_str(), "{name}");
        assert_eq!(summary["outcome"], outcome.as_str(), "{name}");
        let args = rec.worktree_path.join("install.args");
        if installed {
            assert_eq!(stored.mode, DepsMode::Installed);
            assert_eq!(fs::read_to_string(args).unwrap(), "ci\n--ignore-scripts\n");
            assert!(rec
                .worktree_path
                .join("node_modules/left-pad/package.json")
                .is_file());
        } else {
            assert_eq!(stored.mode, DepsMode::None, "{name}");
            assert!(
                !args.exists(),
                "{name}: nothing is installed without a lockfile"
            );
            // A re-check of the same inputs keeps the same true status.
            match ws.recheck_deps(&rec.worktree_id).unwrap() {
                tamma_git::DepsRecheck::Unchanged(Some(r)) => assert_eq!(r.outcome, outcome),
                other => panic!("{name}: {other:?}"),
            }
            // Asked to run an install anyway, it installs nothing and keeps the true status.
            assert_eq!(
                ws.run_deps_install(&rec.worktree_id).unwrap().outcome,
                outcome
            );
            assert!(!rec.worktree_path.join("install.args").exists(), "{name}");
        }
    }
}
