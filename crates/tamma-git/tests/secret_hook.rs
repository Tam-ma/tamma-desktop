//! The default-on pre-commit hook: install, chain, refuse and remove, against real system Git.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_git::secret_hook::{
    self, created_script, find_block, install, remove, staged_secret_names, HookMode, HookRecord,
    InstallOutcome, ProjectHook, Refusal, RemoveOutcome, Store,
};
use tamma_git::Git;

#[cfg(windows)]
use tamma_git::secret_hook::install_for;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed ({})",
        args[0],
        out.status
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

struct Fx {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    repo: PathBuf,
    /// A stand-in for the bundled `tamma` binary, outside the repository.
    cli: PathBuf,
}

impl Fx {
    fn new() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let repo = base.join("repo");
        std::fs::create_dir(&repo).unwrap();
        init(&repo);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);
        let bin = base.join("Tamma App").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let cli = bin.join(if cfg!(windows) { "tamma.exe" } else { "tamma" });
        std::fs::write(&cli, "stand-in").unwrap();
        Fx {
            _tmp: tmp,
            base,
            repo,
            cli,
        }
    }

    fn hook(&self) -> PathBuf {
        secret_hook::hook_path(&sys(), &self.repo).unwrap()
    }

    fn install(&self, prior: Option<&HookRecord>) -> InstallOutcome {
        install(&sys(), &self.repo, &self.cli, prior).unwrap()
    }
}

fn init(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    // A personal core.hooksPath would make every case a refusal.
    git(dir, &["config", "core.hooksPath", ""]);
    git(dir, &["config", "--unset", "core.hooksPath"]);
}

fn sys() -> Git {
    Git::system().unwrap()
}

fn installed(outcome: InstallOutcome) -> HookRecord {
    match outcome {
        InstallOutcome::Installed(r) => r,
        other => panic!("expected Installed, got {other:?}"),
    }
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn literal(cli: &Path) -> String {
    secret_hook::cli_literal(cli, cfg!(windows)).unwrap()
}

#[test]
fn no_hook_gets_a_tamma_file_that_is_idempotent_and_removed_exactly() {
    let fx = Fx::new();
    let hook = fx.hook();
    assert!(hook.starts_with(fx.repo.join(".git")));
    let record = installed(fx.install(None));
    assert_eq!(record.mode, HookMode::Created);
    assert_eq!(record.hook_path, hook);
    let bytes = std::fs::read(&hook).unwrap();
    assert_eq!(bytes, created_script(&literal(&fx.cli)).as_bytes());
    assert!(!bytes.contains(&b'\r'), "LF only");
    assert_eq!(record.digest, secret_hook::digest(&bytes));
    #[cfg(unix)]
    assert_eq!(mode(&hook), 0o755);

    // Installing again writes nothing.
    match fx.install(Some(&record)) {
        InstallOutcome::Unchanged(again) => assert_eq!(again, record),
        other => panic!("{other:?}"),
    }
    assert_eq!(std::fs::read(&hook).unwrap(), bytes);

    assert_eq!(remove(&record).unwrap(), RemoveOutcome::Deleted);
    assert!(!hook.exists());
    assert_eq!(remove(&record).unwrap(), RemoveOutcome::NothingToRemove);
}

#[test]
fn a_moved_binary_rewrites_the_hook_in_place() {
    let fx = Fx::new();
    let first = installed(fx.install(None));
    let moved = fx.base.join("Moved").join("tamma");
    std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
    std::fs::write(&moved, "stand-in").unwrap();
    let second = installed(install(&sys(), &fx.repo, &moved, Some(&first)).unwrap());
    assert_eq!(second.mode, HookMode::Created);
    assert_eq!(second.cli, moved);
    assert_eq!(
        std::fs::read(fx.hook()).unwrap(),
        created_script(&literal(&moved)).as_bytes()
    );
    assert_eq!(remove(&second).unwrap(), RemoveOutcome::Deleted);
}

#[test]
fn a_shell_hook_with_crlf_is_chained_byte_for_byte_and_restored_exactly() {
    let fx = Fx::new();
    let hook = fx.hook();
    let theirs = b"#!/bin/sh\r\n# my lint\r\nnpm run lint\r\nexit 0\r\n".to_vec();
    std::fs::write(&hook, &theirs).unwrap();
    #[cfg(unix)]
    set_mode(&hook, 0o700);

    let record = installed(fx.install(None));
    assert_eq!(record.mode, HookMode::Chained);
    let after = std::fs::read(&hook).unwrap();
    let range = find_block(&after).unwrap();
    // Right after the shebang line, and every other byte is theirs.
    assert_eq!(range.start, b"#!/bin/sh\r\n".len());
    let mut without = after[..range.start].to_vec();
    without.extend_from_slice(&after[range.end..]);
    assert_eq!(without, theirs);
    assert!(
        !after[range.clone()].contains(&b'\r'),
        "the block is LF only"
    );
    assert_eq!(record.digest, secret_hook::digest(&after[range]));
    #[cfg(unix)]
    assert_eq!(mode(&hook), 0o700);

    assert!(matches!(
        fx.install(Some(&record)),
        InstallOutcome::Unchanged(_)
    ));
    assert_eq!(std::fs::read(&hook).unwrap(), after);

    assert_eq!(remove(&record).unwrap(), RemoveOutcome::Cut);
    assert_eq!(std::fs::read(&hook).unwrap(), theirs);
    #[cfg(unix)]
    assert_eq!(mode(&hook), 0o700);
}

#[test]
fn bash_and_env_shebangs_chain_and_a_shebang_without_newline_comes_back_exactly() {
    let fx = Fx::new();
    let hook = fx.hook();
    for theirs in [
        &b"#!/usr/bin/env bash\nset -e\necho ok\n"[..],
        b"#!/bin/bash",
    ] {
        std::fs::write(&hook, theirs).unwrap();
        #[cfg(unix)]
        set_mode(&hook, 0o700);
        let record = installed(fx.install(None));
        assert_eq!(record.mode, HookMode::Chained);
        assert_eq!(record.added_newline, !theirs.ends_with(b"\n"));
        // Refreshing keeps what was added.
        let again = match fx.install(Some(&record)) {
            InstallOutcome::Unchanged(r) => r,
            other => panic!("{other:?}"),
        };
        assert_eq!(again, record);
        assert_eq!(remove(&record).unwrap(), RemoveOutcome::Cut);
        assert_eq!(std::fs::read(&hook).unwrap(), theirs);
    }
}

#[test]
fn other_hooks_are_refused_with_a_reason_and_left_alone() {
    let fx = Fx::new();
    let hook = fx.hook();
    let cases: [(&[u8], Refusal); 6] = [
        (b"#!/usr/bin/env python3\nprint('hi')\n", Refusal::NotShell),
        (b"#!/usr/bin/env node\n", Refusal::NotShell),
        (b"\x7fELF\x02\x01\x01\x00\x00\x00", Refusal::NotShell),
        (
            b"#!/usr/bin/env bash\n# File generated by pre-commit: https://pre-commit.com\n",
            Refusal::PreCommitFramework,
        ),
        (
            b"#!/bin/sh\ncall_lefthook run \"pre-commit\" \"$@\"\n",
            Refusal::Lefthook,
        ),
        (
            b"#!/bin/sh\n. \"$(dirname \"$0\")/husky.sh\"\n",
            Refusal::Husky,
        ),
    ];
    for (bytes, refusal) in cases {
        std::fs::write(&hook, bytes).unwrap();
        #[cfg(unix)]
        set_mode(&hook, 0o700);
        assert_eq!(
            fx.install(None),
            InstallOutcome::Refused(refusal),
            "{:?}",
            String::from_utf8_lossy(bytes)
        );
        assert_eq!(std::fs::read(&hook).unwrap(), bytes);
    }
}

#[cfg(unix)]
#[test]
fn an_existing_non_executable_hook_is_refused_without_changing_it() {
    let fx = Fx::new();
    let hook = fx.hook();
    let user = b"#!/bin/sh\nexit 0\n";
    std::fs::write(&hook, user).unwrap();
    set_mode(&hook, 0o644);
    assert_eq!(
        fx.install(None),
        InstallOutcome::Refused(Refusal::NotExecutable)
    );
    assert_eq!(std::fs::read(&hook).unwrap(), user);
    assert_eq!(mode(&hook), 0o644);
}

#[test]
fn any_core_hooks_path_is_refused() {
    let fx = Fx::new();
    git(&fx.repo, &["config", "core.hooksPath", ".husky/_"]);
    assert_eq!(
        fx.install(None),
        InstallOutcome::Refused(Refusal::HooksPathHusky)
    );
    git(
        &fx.repo,
        &["config", "core.hooksPath", "/home/dev/.githooks"],
    );
    assert_eq!(
        fx.install(None),
        InstallOutcome::Refused(Refusal::HooksPath)
    );
    git(&fx.repo, &["config", "core.hooksPath", ""]);
    assert_eq!(
        fx.install(None),
        InstallOutcome::Refused(Refusal::HooksPath)
    );
    assert!(!fx.repo.join(".git/hooks/pre-commit").exists());
    assert!(!fx.repo.join("pre-commit").exists());
    assert!(!fx.repo.join(".husky").exists());
}

#[cfg(unix)]
#[test]
fn a_shared_hooks_directory_is_never_modified() {
    let fx = Fx::new();
    let record = installed(fx.install(None));
    let hooks = record.hook_path.parent().unwrap();
    let shared = fx.base.join("shared-hooks");
    std::fs::rename(hooks, &shared).unwrap();
    std::os::unix::fs::symlink(&shared, hooks).unwrap();

    assert_eq!(
        fx.install(Some(&record)),
        InstallOutcome::Refused(Refusal::NotAFile)
    );
    assert_eq!(remove(&record).unwrap(), RemoveOutcome::NothingToRemove);
    assert!(shared.join("pre-commit").is_file());
}

#[cfg(unix)]
#[test]
fn a_symlinked_hook_is_refused_and_never_followed() {
    let fx = Fx::new();
    let target = fx.base.join("shared-hook");
    std::fs::write(&target, "#!/bin/sh\necho shared\n").unwrap();
    std::os::unix::fs::symlink(&target, fx.hook()).unwrap();
    assert_eq!(fx.install(None), InstallOutcome::Refused(Refusal::NotAFile));
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "#!/bin/sh\necho shared\n"
    );
}

#[test]
fn only_a_repository_top_folder_with_a_safe_binary_gets_the_hook() {
    let fx = Fx::new();
    let sub = fx.repo.join("src");
    std::fs::create_dir(&sub).unwrap();
    assert_eq!(
        install(&sys(), &sub, &fx.cli, None).unwrap(),
        InstallOutcome::Refused(Refusal::NotRepoTop)
    );
    let missing = fx.base.join("gone").join("tamma");
    assert_eq!(
        install(&sys(), &fx.repo, &missing, None).unwrap(),
        InstallOutcome::Refused(Refusal::CliUnavailable)
    );
    let inside = fx.repo.join("tamma");
    std::fs::write(&inside, "x").unwrap();
    assert_eq!(
        install(&sys(), &fx.repo, &inside, None).unwrap(),
        InstallOutcome::Refused(Refusal::CliUnavailable)
    );
    assert!(!fx.hook().exists());
    // A folder without Git is an error the caller shows as "no Git".
    let plain = fx.base.join("plain");
    std::fs::create_dir(&plain).unwrap();
    assert!(install(&sys(), &plain, &fx.cli, None).is_err());
}

#[test]
fn a_linked_worktree_shares_the_hook_in_the_common_dir() {
    let fx = Fx::new();
    let record = installed(fx.install(None));
    let wt = fx.base.join("wt");
    git(
        &fx.repo,
        &["worktree", "add", "-q", "-b", "side", wt.to_str().unwrap()],
    );
    let from_worktree = secret_hook::hook_path(&sys(), &wt).unwrap();
    assert_eq!(
        tamma_core::paths::canonicalize(from_worktree).unwrap(),
        tamma_core::paths::canonicalize(&record.hook_path).unwrap()
    );
}

#[test]
fn a_submodule_is_never_touched() {
    let fx = Fx::new();
    let lib = fx.base.join("lib");
    std::fs::create_dir(&lib).unwrap();
    init(&lib);
    std::fs::write(lib.join("lib.txt"), "lib\n").unwrap();
    git(&lib, &["add", "-A"]);
    git(&lib, &["commit", "-q", "--no-verify", "-m", "lib"]);
    git(
        &fx.repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            lib.to_str().unwrap(),
            "vendor/lib",
        ],
    );
    let sub_hook = secret_hook::hook_path(&sys(), &fx.repo.join("vendor/lib")).unwrap();
    let before = std::fs::read(&sub_hook).ok();
    installed(fx.install(None));
    assert_eq!(std::fs::read(&sub_hook).ok(), before);
    assert_ne!(
        tamma_core::paths::canonicalize(fx.hook()).unwrap(),
        tamma_core::paths::canonicalize(sub_hook.parent().unwrap())
            .unwrap()
            .join("pre-commit")
    );
    // The submodule is its own repository: installing there from the top is refused.
    assert_eq!(
        install(&sys(), &fx.repo.join("vendor"), &fx.cli, None).unwrap(),
        InstallOutcome::Refused(Refusal::NotRepoTop)
    );
}

#[test]
fn an_edited_tamma_file_loses_only_the_block_on_removal() {
    let fx = Fx::new();
    let record = installed(fx.install(None));
    let mut bytes = std::fs::read(&record.hook_path).unwrap();
    bytes.extend_from_slice(b"echo mine\n");
    std::fs::write(&record.hook_path, &bytes).unwrap();
    assert_eq!(remove(&record).unwrap(), RemoveOutcome::Cut);
    assert_eq!(
        std::fs::read_to_string(&record.hook_path).unwrap(),
        "#!/bin/sh\necho mine\n"
    );
}

/// Git for Windows runs hooks with its own `sh`: LF only, a quoted path with forward slashes.
#[cfg(windows)]
#[test]
fn windows_hooks_have_a_forward_slash_quoted_path() {
    let fx = Fx::new();
    let record = installed(install_for(&sys(), &fx.repo, &fx.cli, None, true).unwrap());
    let text = std::fs::read_to_string(&record.hook_path).unwrap();
    assert!(!text.contains('\r'));
    assert!(!text.contains('\\'));
    let quoted = format!("\"{}\"", fx.cli.to_str().unwrap().replace('\\', "/"));
    assert!(text.contains(&format!("exec {quoted} hook pre-commit")));
}

#[test]
fn the_store_keeps_switches_and_remove_all_removes_every_hook() {
    let fx = Fx::new();
    let path = Store::path(&fx.base.join("state"));
    let mut store = Store::load(&path).unwrap();
    let record = installed(fx.install(None));
    store.projects.insert(
        "p1".into(),
        ProjectHook {
            enabled: Some(true),
            install: Some(record.clone()),
            state: Some("installed".into()),
            reason: None,
        },
    );
    store.enabled = false;
    store.save(&path).unwrap();
    #[cfg(unix)]
    assert_eq!(mode(&path), 0o600);
    let mut loaded = Store::load(&path).unwrap();
    assert_eq!(loaded, store);
    assert!(loaded.effective("p1"));
    assert!(!loaded.effective("other"));
    assert_eq!(loaded.remove_all(), (1, 0));
    assert!(!record.hook_path.exists());
    assert_eq!(loaded.projects["p1"].install, None);
    assert_eq!(loaded.projects["p1"].enabled, Some(true));
    assert!(Store::load(&fx.base.join("broken.json")).is_ok());
    std::fs::write(fx.base.join("broken.json"), "{").unwrap();
    assert!(Store::load(&fx.base.join("broken.json")).is_err());
}

/// A staged secret the test can't read: the check must never open it.
fn stage_unreadable(repo: &Path, rel: &str) {
    let path = repo.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "TOKEN=canary\n").unwrap();
    git(repo, &["add", "--", rel]);
    #[cfg(unix)]
    set_mode(&path, 0o000);
}

#[test]
fn the_check_reads_staged_names_only() {
    let fx = Fx::new();
    stage_unreadable(&fx.repo, ".env");
    stage_unreadable(&fx.repo, "config/my keys/id_ed25519");
    stage_unreadable(&fx.repo, "مفاتيح/.env.production");
    std::fs::write(fx.repo.join(".env.example"), "TOKEN=\n").unwrap();
    git(&fx.repo, &["add", "--", ".env.example"]);
    let mut names = staged_secret_names(Path::new("git"), &fx.repo).unwrap();
    names.sort();
    assert!(
        names
            == [
                ".env",
                "config/my keys/id_ed25519",
                "مفاتيح/.env.production"
            ]
    );
}

#[test]
fn a_staged_removal_is_the_fix_and_never_a_finding() {
    let fx = Fx::new();
    std::fs::write(fx.repo.join(".env"), "TOKEN=canary\n").unwrap();
    git(&fx.repo, &["add", "--", ".env"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "oops"]);
    git(&fx.repo, &["rm", "-q", "--cached", "--", ".env"]);
    assert!(staged_secret_names(Path::new("git"), &fx.repo)
        .unwrap()
        .is_empty());
}

#[test]
fn the_check_works_before_the_first_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    init(&repo);
    stage_unreadable(&repo, "server.pem");
    assert!(staged_secret_names(Path::new("git"), &repo).unwrap() == ["server.pem"]);
}

#[test]
fn installed_hook_is_recognized_again_from_the_bundled_cli() {
    let fx = Fx::new();
    #[cfg(unix)]
    set_mode(&fx.cli, 0o755);
    let cli = secret_hook::BundledCli::beside(&fx.cli).unwrap();
    let common = fx.repo.join(".git");
    assert!(!cli.is_pure_hook(&common, &[]));
    let record = installed(fx.install(None));
    assert!(cli.is_pure_hook(&common, &[]));
    assert_eq!(cli.into_path(), fx.cli);
    remove(&record).unwrap();
    assert!(!fx.hook().exists());
}
