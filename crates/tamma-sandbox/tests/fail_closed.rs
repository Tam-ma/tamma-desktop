//! Fail closed on every OS: a backend that does not confine never yields a confined spawn, and
//! policies that would widen the limits are refused. Neutral temporary folders only.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use tamma_core::process::Cmd as Command;

use tamma_sandbox::{
    Backend, BackendKind, Check, Policy, PolicyError, ProbeLaunch, Purpose, RunPaths, Sandbox,
    SandboxConfig, Unavailable,
};

/// "Confines" by running the probe as is.
#[derive(Debug)]
struct NoConfinement;

impl Backend for NoConfinement {
    fn kind(&self) -> BackendKind {
        BackendKind::Seatbelt
    }
    fn check_available(&self) -> Result<(), Unavailable> {
        Ok(())
    }
    fn wrap(&self, _policy: &Policy, probe: ProbeLaunch) -> Result<Command, Unavailable> {
        let mut cmd = Command::new(probe.program());
        cmd.args(probe.args());
        Ok(cmd)
    }
}

/// Runs a fixed program instead of the probe: no report at all.
#[derive(Debug)]
struct SkipsTheProbe;

impl Backend for SkipsTheProbe {
    fn kind(&self) -> BackendKind {
        BackendKind::Seatbelt
    }
    fn check_available(&self) -> Result<(), Unavailable> {
        Ok(())
    }
    fn wrap(&self, _policy: &Policy, probe: ProbeLaunch) -> Result<Command, Unavailable> {
        // The probe in noop mode with a malformed nonce: exits without a report.
        let mut cmd = Command::new(probe.program());
        cmd.args(["tamma-sandbox-probe", "v1", "noop", "--nonce", "bad"]);
        Ok(cmd)
    }
}

struct Dirs {
    _dir: tempfile::TempDir,
    home: PathBuf,
    state: PathBuf,
    run: PathBuf,
    scratch: PathBuf,
}

fn dirs() -> Dirs {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let home = root.join("home");
    let state = home.join(".tamma");
    let run = state.join("worktrees").join("r");
    let scratch = state.join("worktrees").join("scratch").join("r");
    for d in [&run, &scratch] {
        std::fs::create_dir_all(d).unwrap();
    }
    Dirs {
        _dir: dir,
        home,
        state,
        run,
        scratch,
    }
}

fn config(d: &Dirs) -> SandboxConfig {
    SandboxConfig {
        probe: PathBuf::from(env!("CARGO_BIN_EXE_tamma-sandbox-probe")),
        state_root: d.state.clone(),
        home: d.home.clone(),
    }
}

fn paths(d: &Dirs, run: &Path, scratch: &Path) -> RunPaths {
    RunPaths {
        run_root: run.to_path_buf(),
        scratch: scratch.to_path_buf(),
        home: d.home.clone(),
        state_root: d.state.clone(),
    }
}

#[test]
fn a_backend_that_does_not_confine_fails_the_self_test() {
    let d = dirs();
    let err = Sandbox::start_with(Arc::new(NoConfinement), &config(&d)).unwrap_err();
    assert_eq!(err, Unavailable::CheckFailed(Check::ReadDenied));
    assert_eq!(err.code(), "check.read_denied");
}

#[test]
fn a_backend_that_skips_the_probe_fails_the_self_test() {
    let d = dirs();
    let err = Sandbox::start_with(Arc::new(SkipsTheProbe), &config(&d)).unwrap_err();
    assert_eq!(err, Unavailable::NoReport);
}

#[test]
fn an_untrusted_probe_is_refused() {
    let d = dirs();
    let mut c = config(&d);
    c.probe = PathBuf::from("tamma-sandbox-probe");
    assert_eq!(
        Sandbox::start_with(Arc::new(NoConfinement), &c).unwrap_err(),
        Unavailable::ProbeUntrusted
    );
    c.probe = d.run.clone();
    assert_eq!(
        Sandbox::start_with(Arc::new(NoConfinement), &c).unwrap_err(),
        Unavailable::ProbeUntrusted
    );
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
#[test]
fn no_backend_yet_means_unavailable() {
    let d = dirs();
    assert_eq!(
        Sandbox::start(&config(&d)).unwrap_err(),
        Unavailable::UnsupportedOs
    );
}

#[test]
fn run_roots_that_would_widen_the_limits_are_refused() {
    let d = dirs();
    let build = |run: &Path, scratch: &Path| {
        Policy::builder(Purpose::AgentCommand, paths(&d, run, scratch))
            .build()
            .err()
    };
    assert_eq!(build(&d.run, &d.scratch), None);
    // The home folder, the state root, or a folder holding them.
    assert_eq!(build(&d.home, &d.scratch), Some(PolicyError::RootTooBroad));
    assert_eq!(build(&d.run, &d.state), Some(PolicyError::RootTooBroad));
    assert_eq!(
        build(d.home.parent().unwrap(), &d.scratch),
        Some(PolicyError::RootTooBroad)
    );
    // Inside a denied region other than the state root.
    for denied in [".ssh/x", ".claude-work/x", ".codex/x", ".config/x"] {
        let p = d.home.join(denied);
        std::fs::create_dir_all(&p).unwrap();
        assert_eq!(
            build(&p, &d.scratch),
            Some(PolicyError::RootInDenied),
            "{denied}"
        );
    }
    // Relative or missing.
    assert_eq!(
        build(Path::new("run"), &d.scratch),
        Some(PolicyError::NotAbsolute)
    );
    assert_eq!(
        build(&d.run.join("missing"), &d.scratch),
        Some(PolicyError::PathMissing)
    );
}

#[test]
fn extra_read_roots_and_write_files_are_checked() {
    let d = dirs();
    let b = || Policy::builder(Purpose::SetupStep, paths(&d, &d.run, &d.scratch));
    assert_eq!(
        b().read_only(&d.home).build().err(),
        Some(PolicyError::ReadRootTooBroad)
    );
    assert_eq!(
        b().read_only(d.state.parent().unwrap()).build().err(),
        Some(PolicyError::ReadRootTooBroad)
    );
    let secret = d.home.join(".ssh");
    std::fs::create_dir_all(&secret).unwrap();
    std::fs::write(secret.join("k"), "x").unwrap();
    assert_eq!(
        b().write_file(secret.join("k")).build().err(),
        Some(PolicyError::WriteFileRejected)
    );
    assert_eq!(
        b().write_file(&d.run).build().err(),
        Some(PolicyError::WriteFileRejected)
    );
    std::fs::write(d.home.join(".env.prod"), "x").unwrap();
    assert_eq!(
        b().write_file(d.home.join(".env.prod")).build().err(),
        Some(PolicyError::WriteFileRejected)
    );
}

#[test]
fn the_policy_keeps_the_run_git_folder_unwritable_and_sets_the_environment() {
    let d = dirs();
    let p = Policy::builder(Purpose::DependencyInstall, paths(&d, &d.run, &d.scratch))
        .proxy(4100, vec!["registry.npmjs.org".into()])
        .loopback_ports(vec![3000, 4100])
        .build()
        .unwrap();
    let run = std::fs::canonicalize(&d.run).unwrap();
    assert!(p.may_write(&run.join("src/main.rs")));
    assert!(!p.may_write(&run.join(".git/hooks/pre-commit")));
    assert!(!p.may_write(&d.home.join("x")));
    assert_eq!(p.network().allowed_ports(), vec![3000, 4100]);
    let env: std::collections::HashMap<_, _> = p.env().iter().cloned().collect();
    let scratch = std::fs::canonicalize(&d.scratch).unwrap();
    assert_eq!(env["TMPDIR"], scratch.to_string_lossy());
    assert_eq!(env["HTTPS_PROXY"], "http://127.0.0.1:4100");
    assert!(env["npm_config_cache"].starts_with(&*scratch.to_string_lossy()));
    // No proxy: no proxy variables.
    let p = Policy::builder(Purpose::GitHook, paths(&d, &d.run, &d.scratch))
        .build()
        .unwrap();
    assert!(p
        .env()
        .iter()
        .all(|(k, _)| !k.to_lowercase().contains("proxy")));
    assert!(p.network().allowed_ports().is_empty());
}

#[test]
fn the_deny_list_covers_secrets_other_apps_and_the_state_root() {
    let d = dirs();
    let p = Policy::builder(Purpose::AgentCommand, paths(&d, &d.run, &d.scratch))
        .build()
        .unwrap();
    let home = std::fs::canonicalize(&d.home).unwrap();
    let denied = |path: &Path| {
        p.deny_read().iter().any(|rule| match rule {
            tamma_sandbox::Deny::Path(x) => path.starts_with(x),
            tamma_sandbox::Deny::Prefix(x) => {
                path.to_string_lossy().starts_with(&*x.to_string_lossy())
            }
            tamma_sandbox::Deny::Name(n) => path
                .file_name()
                .is_some_and(|f| f.to_string_lossy().starts_with(n.as_str())),
        })
    };
    for rel in [
        ".ssh/id_ed25519",
        ".aws/credentials",
        ".t3/x",
        ".claude/x",
        ".claude.json",
        ".claude-other/x",
        ".codex/auth.json",
        ".gemini/x",
        ".tamma/x",
        "project/.env",
    ] {
        assert!(denied(&home.join(rel)), "{rel}");
    }
    assert!(!denied(&home.join(".nvm/versions/node/bin/node")));
}

#[test]
fn run_roots_holding_a_denied_path_are_refused() {
    let d = dirs();
    let build = |run: &Path| {
        Policy::builder(Purpose::AgentCommand, paths(&d, run, &d.scratch))
            .build()
            .err()
    };
    // Each holds a denied path; the run would beat the deny rule.
    for (folder, inner) in [
        ("Library", "Keychains"),
        (".cargo", "credentials.toml"),
        (".local", "share/keyrings"),
    ] {
        let root = d.home.join(folder);
        std::fs::create_dir_all(root.join(inner)).unwrap();
        assert_eq!(build(&root), Some(PolicyError::RootInDenied), "{folder}");
    }
}

#[test]
fn ports_and_folders_are_checked() {
    let d = dirs();
    let b = || Policy::builder(Purpose::AgentCommand, paths(&d, &d.run, &d.scratch));
    assert_eq!(
        b().loopback_ports(vec![3000, 0]).build().err(),
        Some(PolicyError::BadPort)
    );
    assert_eq!(
        b().proxy(0, vec![]).build().err(),
        Some(PolicyError::BadPort)
    );
    let file = d.run.join("file");
    std::fs::write(&file, "x").unwrap();
    assert_eq!(
        Policy::builder(Purpose::AgentCommand, paths(&d, &file, &d.scratch))
            .build()
            .err(),
        Some(PolicyError::NotADirectory)
    );
}

#[test]
fn deny_write_beats_write_files_and_env_folders_are_never_writable() {
    let d = dirs();
    // A run folder outside the state root, with its own `.git`.
    let run = d.home.join("work").join("run");
    let git = run.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("COMMIT_EDITMSG"), "x").unwrap();
    let p = Policy::builder(Purpose::GitHook, paths(&d, &run, &d.scratch))
        .write_file(git.join("COMMIT_EDITMSG"))
        .build()
        .unwrap();
    let run = std::fs::canonicalize(&run).unwrap();
    assert!(p
        .write_files()
        .contains(&run.join(".git").join("COMMIT_EDITMSG")));
    assert!(!p.may_write(&run.join(".git").join("COMMIT_EDITMSG")));
    assert!(p.may_write(&run.join("src")));
    // A writable file under a `.env*` folder (any letter case on macOS) is refused.
    let env_dir = d.home.join("proj").join(".env.d");
    std::fs::create_dir_all(&env_dir).unwrap();
    std::fs::write(env_dir.join("msg"), "x").unwrap();
    assert_eq!(
        Policy::builder(Purpose::GitHook, paths(&d, &d.run, &d.scratch))
            .write_file(env_dir.join("msg"))
            .build()
            .err(),
        Some(PolicyError::WriteFileRejected)
    );
}

#[cfg(unix)]
#[test]
fn a_toolchain_folder_that_leads_to_home_is_left_out() {
    let d = dirs();
    std::os::unix::fs::symlink(&d.home, d.home.join(".nvm")).unwrap();
    let p = Policy::builder(Purpose::AgentCommand, paths(&d, &d.run, &d.scratch))
        .build()
        .unwrap();
    let home = std::fs::canonicalize(&d.home).unwrap();
    assert!(p.read_roots().iter().all(|r| !home.starts_with(r)));
}

#[test]
fn short_names_are_not_mistaken_for_denied_prefixes() {
    let d = dirs();
    // `~/.c` is a prefix of `~/.claude`'s text but holds nothing denied.
    let root = d.home.join(".c");
    std::fs::create_dir_all(&root).unwrap();
    assert!(
        Policy::builder(Purpose::AgentCommand, paths(&d, &root, &d.scratch))
            .build()
            .is_ok()
    );
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn denied_prefixes_ignore_letter_case() {
    let d = dirs();
    let root = d.home.join(".Claude-work").join("x");
    std::fs::create_dir_all(&root).unwrap();
    assert_eq!(
        Policy::builder(Purpose::AgentCommand, paths(&d, &root, &d.scratch))
            .build()
            .err(),
        Some(PolicyError::RootInDenied)
    );
}

#[test]
fn all_purposes_keep_their_identity_and_run_folders_in_the_built_policy() {
    let d = dirs();
    for (purpose, code) in [
        (Purpose::AgentCommand, "agent_command"),
        (Purpose::GitHook, "git_hook"),
        (Purpose::SetupStep, "setup_step"),
        (Purpose::DependencyInstall, "dependency_install"),
    ] {
        let p = Policy::builder(purpose, paths(&d, &d.run, &d.scratch))
            .build()
            .unwrap();
        assert_eq!(p.purpose(), purpose);
        assert_eq!(p.purpose().code(), code);
        assert_eq!(p.home(), d.home);
        assert_eq!(p.state_root(), d.state);
        assert_eq!(p.run_root(), d.run);
        assert_eq!(p.scratch(), d.scratch);
    }
    let err = Policy::builder(Purpose::SetupStep, paths(&d, &d.run, &d.scratch))
        .loopback_ports(vec![0])
        .build()
        .unwrap_err();
    assert_eq!(err.code(), "policy.bad_port");
}

#[test]
fn platform_default_uses_the_first_backend_in_the_fallback_order() {
    let candidates = tamma_sandbox::platform_backends();
    assert_eq!(
        tamma_sandbox::platform_backend().map(|b| b.kind()),
        candidates
            .first()
            .map(|b| b.kind())
            .ok_or(Unavailable::UnsupportedOs)
    );
}
