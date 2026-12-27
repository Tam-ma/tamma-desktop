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

/// Device files a confined command may read and write. Never all of `/dev`: other terminals
/// (`/dev/ttys*`, `/dev/pts/*`) and the controlling terminal (`/dev/tty`) would let it read
/// keystrokes and write escape sequences into the person's terminals.
#[cfg(unix)]
pub const DEVICE_FILES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/random",
    "/dev/urandom",
    "/dev/dtracehelper",
    "/dev/autofs_nowait",
];

/// System folders (and a few single files) toolchains need, for this OS. Existing ones only,
/// canonical.
pub fn system_read_roots() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    let roots: &[&str] = &[
        "/usr",
        "/bin",
        "/sbin",
        "/System",
        // Not all of `/Library`: no Preferences, Logs, Caches, Keychains, Application Support.
        "/Library/Frameworks",
        "/Library/Developer",
        "/Library/Apple",
        "/Library/Java",
        "/Library/Python",
        "/opt",
        "/private/etc",
        "/private/var/db/timezone",
        // `/bin/sh` and `xcrun` shims pick their tool from here.
        "/private/var/select",
        "/Applications/Xcode.app",
        // Xcode's license acceptance, which every `xcrun` tool checks.
        "/Library/Preferences/com.apple.dt.Xcode.plist",
        // The active developer folder, wherever `xcode-select` points.
        "/private/var/db/xcode_select_link",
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
        "/proc",
        "/sys",
        "/nix/store",
        "/snap",
    ];
    #[cfg(windows)]
    let roots: &[&str] = &[];
    existing(roots.iter().map(PathBuf::from))
}

/// Minimal system read roots needed to run the sandbox probe binary itself during
/// `Sandbox::start_with`'s `Mode::Noop` self-test.
///
/// On Linux, `Plan::new` scans every mounted read root for `.env*` masks. The self-test only
/// executes the probe binary (`Mode::Noop`) and never invokes user toolchains or `/opt` tools, so
/// restricting the self-test to dynamic-linker library folders avoids walking hundreds of thousands
/// of unrelated files in `/opt`, `/usr/share`, `/usr/local`, and `/snap` at daemon startup while
/// keeping every deny rule and confinement check intact.
pub(crate) fn self_test_system_read_roots(probe: &Path) -> Vec<PathBuf> {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut roots: Vec<PathBuf> = [
            "/lib",
            "/lib32",
            "/lib64",
            "/libx32",
            "/usr/lib",
            "/usr/lib32",
            "/usr/lib64",
            "/usr/libx32",
            "/etc",
            "/proc",
            "/sys",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        // On NixOS (or a probe built against Nix), the dynamic linker and libc live in `/nix/store`.
        if probe.starts_with("/nix/store") || Path::new("/etc/NIXOS").exists() {
            roots.push(PathBuf::from("/nix/store"));
        }
        existing(roots.into_iter())
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        let _ = probe;
        system_read_roots()
    }
}

/// Toolchain folders under home: version managers and the shared, read-only cargo registry.
/// Caches tools write to are per run (see the policy's environment), so they are not here.
/// Only the parts of `~/.cargo` a build needs: its `config.toml` and `credentials.toml` can
/// hold registry tokens.
pub fn home_toolchains(home: &Path) -> Vec<PathBuf> {
    existing(HOME_TOOLCHAINS.iter().map(|r| home.join(r)))
}

/// Links on the way to the toolchain folders under home (a linked `~/.cargo`): each must be
/// readable to be followed. The links only; where they lead is a read root.
pub fn home_toolchain_links(home: &Path) -> Vec<PathBuf> {
    let mut links = Vec::new();
    for rel in HOME_TOOLCHAINS {
        let mut at = home.to_path_buf();
        for part in Path::new(rel).components() {
            at.push(part);
            match std::fs::symlink_metadata(&at) {
                Ok(m) if m.file_type().is_symlink() => links.push(at.clone()),
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
    links.sort();
    links.dedup();
    links
}

const HOME_TOOLCHAINS: &[&str] = &[
    ".nvm",
    ".fnm",
    ".local/share/fnm",
    ".volta",
    ".asdf",
    ".local/share/mise",
    ".rustup",
    ".cargo/bin",
    ".cargo/registry",
    ".cargo/git",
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

/// Secrets, other apps' folders and Tamma's state root. Stronger than the read roots; the run
/// and scratch folders beat them.
///
/// Each path is listed as written and, when it (or its folder) is a link, as where it leads:
/// rules match the resolved path, so a linked `~/.cargo` must not leave its credentials
/// readable.
pub fn deny_read(home: &Path, state_root: &Path) -> Vec<Deny> {
    let mut paths = vec![state_root.to_path_buf()];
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
        ".nuget",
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
        ".cargo/config",
        ".cargo/config.toml",
        ".gradle/gradle.properties",
        ".m2/settings.xml",
        ".m2/settings-security.xml",
        "Library/Keychains",
        "Library/Application Support",
        "Library/Cookies",
    ] {
        paths.push(home.join(rel));
    }
    // `~/.claude` itself, where it leads if linked; the prefix rule below covers the rest.
    paths.push(home.join(".claude"));
    paths.push(home.join(".claude.json"));
    #[cfg(target_os = "macos")]
    for p in ["/Library/Keychains", "/Library/Application Support"] {
        paths.push(PathBuf::from(p));
    }
    let mut deny = Vec::new();
    for p in paths {
        let resolved = resolve(&p);
        deny.push(Deny::Path(p.clone()));
        if let Some(r) = resolved.filter(|r| r != &p) {
            deny.push(Deny::Path(r));
        }
    }
    // `~/.claude`, `~/.claude.json`, `~/.claude-<profile>`.
    deny.push(Deny::Prefix(home.join(".claude")));
    deny.push(Deny::Name(".env".to_owned()));
    deny
}

/// Where `p` leads: its canonical path, or its folder's canonical path plus its name when `p`
/// does not exist. Metadata only.
pub(crate) fn resolve(p: &Path) -> Option<PathBuf> {
    if let Ok(r) = std::fs::canonicalize(p) {
        return Some(r);
    }
    let parent = std::fs::canonicalize(p.parent()?).ok()?;
    Some(parent.join(p.file_name()?))
}

fn existing(paths: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    paths
        .filter_map(|p| std::fs::canonicalize(&p).ok())
        .filter(|p| p.exists())
        .collect()
}
