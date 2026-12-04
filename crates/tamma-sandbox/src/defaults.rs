//! Default read roots and deny rules. Names only: nothing here opens a file; existence checks
//! use `metadata` and never read another app's folder.

use std::path::{Path, PathBuf};

use crate::policy::Deny;

/// Where a confined command's discarded config goes.
#[cfg(windows)]
pub const NULL_DEVICE: &str = "NUL";
#[cfg(not(windows))]
pub const NULL_DEVICE: &str = "/dev/null";

/// `PATH` for a confined command whose caller set none.
#[cfg(windows)]
pub const SYSTEM_PATH: &str = r"C:\Windows\System32;C:\Windows";
#[cfg(not(windows))]
pub const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// System folders toolchains need, for this OS. Existing ones only, canonical.
pub fn system_read_roots() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    let roots: &[&str] = &[
        "/usr",
        "/bin",
        "/sbin",
        "/System",
        "/Library",
        "/opt",
        "/private/etc",
        "/private/var/db/timezone",
        "/dev",
        "/Applications/Xcode.app",
    ];
    #[cfg(all(unix, not(target_os = "macos")))]
    let roots: &[&str] = &[
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib32",
        "/lib64",
        "/etc",
        "/opt",
        "/dev",
        "/proc",
        "/sys",
        "/nix/store",
        "/snap",
    ];
    #[cfg(windows)]
    let roots: &[&str] = &[];
    existing(roots.iter().map(PathBuf::from))
}

/// Toolchain folders under home: version managers and the shared, read-only cargo registry.
/// Caches tools write to are per run (see the policy's environment), so they are not here.
pub fn home_toolchains(home: &Path) -> Vec<PathBuf> {
    let rel: &[&str] = &[
        ".nvm",
        ".fnm",
        ".local/share/fnm",
        ".volta",
        ".asdf",
        ".local/share/mise",
        ".rustup",
        ".cargo",
        ".pyenv",
        ".rbenv",
        ".bun",
        ".deno",
        ".local/share/pnpm",
        ".local/share/uv",
        "Library/pnpm",
        "go/pkg/mod",
        ".m2/repository",
        ".gradle/caches",
        ".gradle/wrapper",
    ];
    existing(rel.iter().map(|r| home.join(r)))
}

/// Secrets, other apps' folders and Tamma's state root. Stronger than the read roots; the run
/// and scratch folders beat them.
pub fn deny_read(home: &Path, state_root: &Path) -> Vec<Deny> {
    let mut deny = vec![Deny::Path(state_root.to_path_buf())];
    for rel in [
        ".ssh",
        ".aws",
        ".gnupg",
        ".azure",
        ".kube",
        ".docker",
        ".config",
        ".netrc",
        ".npmrc",
        ".yarnrc",
        ".pypirc",
        ".git-credentials",
        ".gitconfig",
        ".tamma",
        ".t3",
        ".codex",
        ".gemini",
        ".local/share/keyrings",
        ".password-store",
        ".cargo/credentials",
        ".cargo/credentials.toml",
        ".gradle/gradle.properties",
        ".m2/settings.xml",
        ".m2/settings-security.xml",
        "Library/Keychains",
        "Library/Application Support",
        "Library/Cookies",
    ] {
        deny.push(Deny::Path(home.join(rel)));
    }
    // `~/.claude`, `~/.claude.json`, `~/.claude-<profile>`.
    deny.push(Deny::Prefix(home.join(".claude")));
    #[cfg(target_os = "macos")]
    for p in ["/Library/Keychains", "/Library/Application Support"] {
        deny.push(Deny::Path(PathBuf::from(p)));
    }
    deny.push(Deny::Name(".env".to_owned()));
    deny
}

fn existing(paths: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    paths
        .filter_map(|p| std::fs::canonicalize(&p).ok())
        .filter(|p| p.is_dir())
        .collect()
}
