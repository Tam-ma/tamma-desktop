//! The sandbox policy for one run, and its checks.
//!
//! The policy is an allow-list. Only the run folder and its scratch folder are writable. The
//! system folders and a fixed list of toolchain folders are readable. Everything else, home
//! included, is not there. Because nothing below an allowed folder can be taken away again,
//! [`Policy::resolve`] refuses any allowed folder that is, or contains, home, the state root
//! or another app's folder.

use std::path::{Component, Path, PathBuf};

use crate::report::Code;

/// Network access inside the sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Network {
    /// No network at all. The only mode until the run-port proxy exists; then loopback to
    /// the run's own ports will go through that proxy.
    #[default]
    None,
}

/// System folders mounted or allowed read-only (when they exist).
pub const SYSTEM_READ_DIRS: &[&str] = &[
    "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/etc", "/opt", "/nix",
];

/// Folders the run folder and scratch folder may not be in (they are system folders).
pub const SYSTEM_NO_RUN_DIRS: &[&str] = &[
    "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/etc", "/opt", "/nix",
    "/proc", "/sys", "/dev", "/boot", "/run", "/var/run",
];

/// Toolchain folders below home, readable only: nvm, fnm, asdf, mise, rustup and the parts
/// of `~/.cargo` that are not credentials (`~/.cargo/credentials*` stays hidden).
pub const HOME_TOOLCHAINS: &[&str] = &[
    ".nvm",
    ".fnm",
    ".local/share/fnm",
    ".asdf",
    ".local/share/mise",
    ".rustup",
    ".cargo/bin",
    ".cargo/registry",
    ".cargo/git",
    ".cargo/env",
    ".cargo/config.toml",
    ".cargo/config",
];

/// Other apps' folders and secret folders below home. None is ever readable. Every home
/// entry whose name starts with `.claude` is denied too.
pub const HOME_DENIED: &[&str] = &[
    ".t3",
    ".codex",
    ".gemini",
    ".ssh",
    ".aws",
    ".gnupg",
    ".config/gh",
    ".config/gcloud",
    ".netrc",
    ".docker",
    ".kube",
    ".password-store",
    ".azure",
    ".git-credentials",
    ".cargo/credentials",
    ".cargo/credentials.toml",
];

/// Folders the secret-file scan does not enter.
const SCAN_SKIP_DIRS: &[&str] = &[".git", "node_modules", "target"];
/// The most entries the secret-file scan visits before it gives up (fail closed).
pub const SCAN_MAX_ENTRIES: usize = 200_000;
/// The deepest folder level the secret-file scan visits.
pub const SCAN_MAX_DEPTH: usize = 12;

/// The policy for one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// The run folder (the worktree). Writable.
    pub run_dir: PathBuf,
    /// `Workspace::scratch_dir` (`<worktrees root>/scratch/<id>`, mode 0700). Writable;
    /// `TMPDIR` points here.
    pub scratch_dir: PathBuf,
    /// The user's home folder. Hidden except the toolchain folders.
    pub home: PathBuf,
    /// Tamma's state root (`~/.tamma` or `TAMMA_HOME`). Hidden, except the run and scratch
    /// folders when they live below it.
    pub state_root: PathBuf,
    /// Network mode.
    pub network: Network,
}

/// A policy whose folders are canonical and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// Canonical run folder.
    pub run_dir: PathBuf,
    /// Canonical scratch folder.
    pub scratch_dir: PathBuf,
    /// Canonical home folder.
    pub home: PathBuf,
    /// Existing system folders to allow read-only (as given, not canonical: `/bin` may be a
    /// link to `/usr/bin`).
    pub system_read: Vec<PathBuf>,
    /// Existing toolchain paths below home to allow read-only (canonical).
    pub toolchains: Vec<PathBuf>,
    /// Secret files and folders found in the run folder (canonical, below `run_dir`).
    pub secrets_in_run: Vec<PathBuf>,
    /// Network mode.
    pub network: Network,
}

impl Policy {
    /// A no-network policy.
    pub fn new(
        run_dir: impl Into<PathBuf>,
        scratch_dir: impl Into<PathBuf>,
        home: impl Into<PathBuf>,
        state_root: impl Into<PathBuf>,
    ) -> Self {
        Self {
            run_dir: run_dir.into(),
            scratch_dir: scratch_dir.into(),
            home: home.into(),
            state_root: state_root.into(),
            network: Network::None,
        }
    }

    /// Canonicalizes and checks the policy. Fails closed with a closed code.
    pub fn resolve(&self) -> Result<Resolved, Code> {
        for p in [
            &self.run_dir,
            &self.scratch_dir,
            &self.home,
            &self.state_root,
        ] {
            if !p.is_absolute() {
                return Err(Code::PolicyPathInvalid);
            }
        }
        let run_dir = canonical_dir(&self.run_dir)?;
        let scratch_dir = canonical_dir(&self.scratch_dir)?;
        let home = canonical_lenient(&self.home);
        let state_root = canonical_lenient(&self.state_root);
        check_private(&scratch_dir)?;

        let mut denied: Vec<PathBuf> = vec![home.clone(), state_root.clone()];
        denied.extend(home_denied(&home));

        for allowed in [&run_dir, &scratch_dir] {
            if allowed == Path::new("/") {
                return Err(Code::PolicyExposesDenied);
            }
            // The run folder may live below the state root (worktrees do), but it may not
            // contain it, nor contain or sit inside any other denied path.
            for d in &denied {
                if d.starts_with(allowed) {
                    return Err(Code::PolicyExposesDenied);
                }
                if d != &home && d != &state_root && allowed.starts_with(d) {
                    return Err(Code::PolicyExposesDenied);
                }
            }
            for sys in SYSTEM_NO_RUN_DIRS {
                let sys = Path::new(sys);
                if allowed.starts_with(sys) || sys.starts_with(allowed) {
                    return Err(Code::PolicyExposesDenied);
                }
                if let Ok(real) = std::fs::canonicalize(sys) {
                    if allowed.starts_with(&real) || real.starts_with(allowed) {
                        return Err(Code::PolicyExposesDenied);
                    }
                }
            }
        }

        let system_read = SYSTEM_READ_DIRS
            .iter()
            .map(PathBuf::from)
            .filter(|p| p.exists())
            .collect();

        let mut toolchains = Vec::new();
        for rel in HOME_TOOLCHAINS {
            let p = home.join(rel);
            let Ok(real) = std::fs::canonicalize(&p) else {
                continue;
            };
            // A toolchain link that points at a denied folder, or at a folder holding one,
            // is skipped rather than allowed.
            let exposes = denied
                .iter()
                .any(|d| d.starts_with(&real) || (d != &home && real.starts_with(d)));
            if !exposes && real != Path::new("/") {
                toolchains.push(real);
            }
        }

        let secrets_in_run = scan_secrets(&run_dir)?;

        Ok(Resolved {
            run_dir,
            scratch_dir,
            home,
            system_read,
            toolchains,
            secrets_in_run,
            network: self.network,
        })
    }
}

impl Resolved {
    /// `true` when `cwd` is the run folder, the scratch folder or below them.
    pub fn cwd_allowed(&self, cwd: &Path) -> bool {
        let cwd = canonical_lenient(cwd);
        cwd.starts_with(&self.run_dir) || cwd.starts_with(&self.scratch_dir)
    }
}

/// The denied paths below `home` (canonical when they exist), `.claude*` entries included.
pub fn home_denied(home: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = HOME_DENIED
        .iter()
        .map(|rel| canonical_lenient(&home.join(rel)))
        .collect();
    // Names only: listing home does not open anything inside those folders.
    if let Ok(entries) = std::fs::read_dir(home) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(".claude") {
                out.push(canonical_lenient(&entry.path()));
            }
        }
    }
    out
}

fn canonical_dir(p: &Path) -> Result<PathBuf, Code> {
    let real = std::fs::canonicalize(p).map_err(|_| Code::PolicyPathInvalid)?;
    if !real.is_dir() {
        return Err(Code::PolicyPathInvalid);
    }
    Ok(real)
}

/// Canonicalizes the longest existing prefix of `p` and appends the rest, so a path that
/// does not exist yet still compares correctly.
pub fn canonical_lenient(p: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(p) {
        return real;
    }
    let mut rest = Vec::new();
    let mut cur = p.to_path_buf();
    loop {
        if let Ok(real) = std::fs::canonicalize(&cur) {
            let mut out = real;
            for c in rest.iter().rev() {
                out.push(c);
            }
            return normalize(&out);
        }
        match (cur.file_name().map(|n| n.to_os_string()), cur.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                cur = parent.to_path_buf();
            }
            _ => return normalize(p),
        }
    }
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(unix)]
fn check_private(dir: &Path) -> Result<(), Code> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(dir).map_err(|_| Code::PolicyPathInvalid)?;
    // The owner must be this user (known on Linux; elsewhere only the mode is checked).
    let mode_ok = meta.mode() & 0o077 == 0;
    let owner_ok = current_uid().is_none_or(|uid| meta.uid() == uid);
    if mode_ok && owner_ok {
        Ok(())
    } else {
        Err(Code::PolicyScratchNotPrivate)
    }
}

#[cfg(not(unix))]
fn check_private(_dir: &Path) -> Result<(), Code> {
    Ok(())
}

/// The real uid, read from `/proc/self/status` (Linux). `None` elsewhere.
#[cfg(unix)]
fn current_uid() -> Option<u32> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix("Uid:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
}

/// Secret files and folders in `run_dir`, found by name with `tamma-sensitive-paths`.
/// Skips `.git`, `node_modules` and `target`, and never follows links. Fails closed when
/// the folder is too big to scan.
pub fn scan_secrets(run_dir: &Path) -> Result<Vec<PathBuf>, Code> {
    let mut out = Vec::new();
    let mut stack = vec![(run_dir.to_path_buf(), 0usize)];
    let mut seen = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > SCAN_MAX_ENTRIES {
                return Err(Code::SecretScanTooLarge);
            }
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let rel = path.strip_prefix(run_dir).unwrap_or(&path);
            if kind.is_dir() {
                if tamma_sensitive_paths::SECRET_DIRS.contains(&name.as_ref()) {
                    out.push(path);
                    continue;
                }
                if SCAN_SKIP_DIRS.contains(&name.as_ref()) {
                    continue;
                }
                if depth + 1 >= SCAN_MAX_DEPTH {
                    return Err(Code::SecretScanTooLarge);
                }
                stack.push((path, depth + 1));
            } else if tamma_sensitive_paths::is_secret_path(rel) {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        for d in [
            "home/.ssh",
            "home/.tamma/worktrees/r1",
            "home/.claude-x",
            "run",
        ] {
            std::fs::create_dir_all(root.join(d)).expect("mkdir");
        }
        let scratch = root.join("home/.tamma/worktrees/scratch/r1");
        std::fs::create_dir_all(&scratch).expect("mkdir");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o700))
                .expect("chmod");
        }
        Fixture { _dir: dir, root }
    }

    fn policy(f: &Fixture, run: &str) -> Policy {
        Policy::new(
            f.root.join(run),
            f.root.join("home/.tamma/worktrees/scratch/r1"),
            f.root.join("home"),
            f.root.join("home/.tamma"),
        )
    }

    #[test]
    fn worktree_below_the_state_root_is_fine() {
        let f = fixture();
        let r = policy(&f, "home/.tamma/worktrees/r1")
            .resolve()
            .expect("ok");
        assert!(r.run_dir.ends_with("worktrees/r1"));
        assert!(r.cwd_allowed(&r.run_dir.join("src")));
        assert!(!r.cwd_allowed(&f.root.join("home")));
        assert!(!r.cwd_allowed(&r.run_dir.join("..")));
    }

    #[test]
    fn folders_that_expose_denied_paths_are_refused() {
        let f = fixture();
        for run in ["home", "home/.tamma", "home/.ssh", "home/.claude-x", ""] {
            assert_eq!(
                policy(&f, run).resolve(),
                Err(Code::PolicyExposesDenied),
                "{run}"
            );
        }
        assert_eq!(
            policy(&f, "missing").resolve(),
            Err(Code::PolicyPathInvalid)
        );
        let mut p = policy(&f, "run");
        p.run_dir = PathBuf::from("relative");
        assert_eq!(p.resolve(), Err(Code::PolicyPathInvalid));
        let mut p = policy(&f, "run");
        p.run_dir = PathBuf::from("/usr");
        assert_eq!(p.resolve(), Err(Code::PolicyExposesDenied));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn scratch_must_be_private() {
        use std::os::unix::fs::PermissionsExt;
        let f = fixture();
        let scratch = f.root.join("home/.tamma/worktrees/scratch/r1");
        std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        assert_eq!(
            policy(&f, "run").resolve(),
            Err(Code::PolicyScratchNotPrivate)
        );
    }

    #[test]
    fn secret_scan_finds_env_and_key_files_but_skips_git() {
        let f = fixture();
        let run = f.root.join("run");
        for d in ["sub", ".git", "node_modules/x", ".ssh"] {
            std::fs::create_dir_all(run.join(d)).expect("mkdir");
        }
        for file in [
            ".env",
            "sub/server.pem",
            ".git/.env",
            "node_modules/x/.env",
            "a.rs",
        ] {
            std::fs::write(run.join(file), "x").expect("write");
        }
        let found = scan_secrets(&std::fs::canonicalize(&run).expect("canon")).expect("scan");
        let names: Vec<_> = found
            .iter()
            .map(|p| {
                p.strip_prefix(f.root.join("run"))
                    .expect("below")
                    .to_path_buf()
            })
            .collect();
        assert_eq!(
            names,
            vec![
                PathBuf::from(".env"),
                PathBuf::from(".ssh"),
                PathBuf::from("sub/server.pem")
            ]
        );
    }

    #[test]
    fn lenient_canonical_handles_missing_tails() {
        let f = fixture();
        let p = canonical_lenient(&f.root.join("home/nope/../also/x"));
        assert_eq!(p, f.root.join("home/also/x"));
    }
}
