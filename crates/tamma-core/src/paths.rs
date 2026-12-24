//! Canonical state-root resolution.
//!
//! All local modes share one state root: `$TAMMA_HOME` when set, otherwise `~/.tamma`. The
//! root is created owner-only (`0700` on Unix) and canonicalized, so two processes reaching it
//! through different aliases (symlinks, `..` segments) agree on one identity — and therefore on
//! one lock file and one socket.

use std::path::{Path, PathBuf};

use crate::error::CoreError;

/// Canonical paths for project folders, Git arguments and provider working directories.
/// On Windows, ordinary drive paths keep the spelling understood by command-line tools.
pub use dunce::simplified;

/// What one decision has looked at on this thread's disk ([`DiskScope`]).
#[derive(Default)]
struct Looked {
    /// Each path that resolved, and where to.
    canonical: std::collections::HashMap<PathBuf, PathBuf>,
    /// Other looks, by kind and path ([`looked_once`]).
    other: std::collections::HashMap<(&'static str, PathBuf), Box<dyn std::any::Any>>,
}

std::thread_local! {
    static LOOKED: std::cell::RefCell<Option<Looked>> = const { std::cell::RefCell::new(None) };
}

/// The canonical path of `path` ([`dunce::canonicalize`]: links resolved, on Windows in the
/// spelling command-line tools understand). While a [`DiskScope`] is open on this thread, a
/// path that resolved is resolved once: the answer is kept until the scope closes. A path that
/// did not resolve is looked at again each time.
pub fn canonicalize(path: impl AsRef<Path>) -> std::io::Result<PathBuf> {
    let path = path.as_ref();
    let kept = LOOKED.with(|l| {
        l.borrow()
            .as_ref()
            .and_then(|l| l.canonical.get(path).cloned())
    });
    if let Some(real) = kept {
        return Ok(real);
    }
    let real = dunce::canonicalize(path)?;
    LOOKED.with(|l| {
        if let Some(l) = l.borrow_mut().as_mut() {
            l.canonical.insert(path.to_path_buf(), real.clone());
        }
    });
    Ok(real)
}

/// The lines (from 1) of Rust `source` that canonicalize a path some way other than
/// [`canonicalize`]: `std::fs::canonicalize` (or any `fs::canonicalize`, called or brought in
/// by `use`) and `Path::canonicalize()`. Both give `\\?\C:\..` on Windows, which never equals
/// the form [`canonicalize`] gives, so a module that compares paths checks its own source with
/// this in a test. Text after `//` is not looked at.
pub fn other_canonicalizers(source: &str) -> Vec<usize> {
    let word = "canonicalize";
    let method = format!(".{word}(");
    let from_fs = format!("fs::{word}");
    let mut found = Vec::new();
    let mut in_fs_braces = false;
    for (n, line) in source.lines().enumerate() {
        let code = line.split_once("//").map_or(line, |(code, _)| code);
        in_fs_braces |= code.contains("fs::{");
        if code.contains(&method)
            || code.contains(&from_fs)
            || (in_fs_braces && code.contains(word))
        {
            found.push(n + 1);
        }
        if code.contains('}') {
            in_fs_braces = false;
        }
    }
    found
}

/// When the file `meta` describes was last written, changed or put in place. Unix's change time
/// cannot be set by a program; Windows has none here, so it is the later of the two times there
/// is, which a program can set.
#[cfg(unix)]
pub fn last_change(meta: &std::fs::Metadata) -> Option<std::time::SystemTime> {
    use std::os::unix::fs::MetadataExt;
    let secs = u64::try_from(meta.ctime()).ok()?;
    let nanos = u32::try_from(meta.ctime_nsec()).ok()?;
    std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(secs, nanos))
}

/// When the file `meta` describes was last written, changed or put in place. Unix's change time
/// cannot be set by a program; Windows has none here, so it is the later of the two times there
/// is, which a program can set.
#[cfg(not(unix))]
pub fn last_change(meta: &std::fs::Metadata) -> Option<std::time::SystemTime> {
    Some(meta.modified().ok()?.max(meta.created().ok()?))
}

/// `look()`, a look at the disk about `path` of the given `kind`, taken once while a
/// [`DiskScope`] is open on this thread (each later ask gets the same answer until it closes),
/// and every time when none is.
pub fn looked_once<T: Clone + 'static>(
    kind: &'static str,
    path: &Path,
    look: impl FnOnce() -> T,
) -> T {
    let key = (kind, path.to_path_buf());
    let kept = LOOKED.with(|l| {
        l.borrow()
            .as_ref()
            .and_then(|l| l.other.get(&key))
            .and_then(|v| v.downcast_ref::<T>())
            .cloned()
    });
    if let Some(v) = kept {
        return v;
    }
    let v = look();
    LOOKED.with(|l| {
        if let Some(l) = l.borrow_mut().as_mut() {
            l.other.insert(key, Box::new(v.clone()));
        }
    });
    v
}

/// One decision's view of the disk. An approval asks the same paths' real places (and whether
/// a folder can be entered, where a path lands) from many checks: each pass over a shell
/// command, each part of it, each component of a path. While a scope is open, each is looked
/// at once on this thread ([`canonicalize`], [`looked_once`]); the decision then reads one
/// state of the disk, and the next decision (or a recheck at dispatch) reads it again. Nested
/// scopes share the outermost one.
#[derive(Debug)]
#[must_use = "the scope ends when dropped"]
pub struct DiskScope {
    outermost: bool,
    /// The memo is this thread's: the scope stays on it.
    _thread: std::marker::PhantomData<*const ()>,
}

impl DiskScope {
    pub fn open() -> Self {
        let outermost = LOOKED.with(|l| {
            let mut l = l.borrow_mut();
            if l.is_some() {
                return false;
            }
            *l = Some(Looked::default());
            true
        });
        Self {
            outermost,
            _thread: std::marker::PhantomData,
        }
    }
}

impl Drop for DiskScope {
    fn drop(&mut self) {
        if self.outermost {
            LOOKED.with(|l| *l.borrow_mut() = None);
        }
    }
}

/// Environment variable overriding the state root.
pub const TAMMA_HOME_ENV: &str = "TAMMA_HOME";

/// Longest socket path we allow. `sun_path` is 104 bytes on macOS and 108 on Linux, including
/// the trailing NUL.
pub const MAX_UNIX_SOCKET_PATH: usize = 103;

/// The canonical, owner-only daemon state directory.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StateRoot {
    root: PathBuf,
}

impl StateRoot {
    /// Resolves from `$TAMMA_HOME` or `~/.tamma`, creating it if needed.
    pub fn resolve() -> Result<Self, CoreError> {
        Self::resolve_from(std::env::var_os(TAMMA_HOME_ENV).map(PathBuf::from))
    }

    /// Resolves an explicit override (or the default when `None`).
    pub fn resolve_from(explicit: Option<PathBuf>) -> Result<Self, CoreError> {
        let raw = match explicit {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => default_root()?,
        };
        Self::open(&raw)
    }

    /// Creates (if needed), secures and canonicalizes `path`.
    pub fn open(path: &Path) -> Result<Self, CoreError> {
        if !path.is_absolute() {
            return Err(CoreError::StateRoot(format!(
                "state root must be an absolute path (got `{}`)",
                path.display()
            )));
        }
        std::fs::create_dir_all(path)?;
        let root = std::fs::canonicalize(path)?;
        if !root.is_dir() {
            return Err(CoreError::StateRoot(format!(
                "`{}` is not a directory",
                root.display()
            )));
        }
        secure_dir(&root)?;
        let state = StateRoot { root };
        for dir in [state.blobs_dir(), state.logs_dir()] {
            std::fs::create_dir_all(&dir)?;
            secure_dir(&dir)?;
        }
        Ok(state)
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    pub fn db_path(&self) -> PathBuf {
        self.root.join("tamma.db")
    }

    pub fn lock_path(&self) -> PathBuf {
        self.root.join("daemon.lock")
    }

    pub fn pid_path(&self) -> PathBuf {
        self.root.join("daemon.pid")
    }

    /// Store B, the context store (`tamma-context`): created and secured by B itself when it
    /// opens, never by store A.
    pub fn context_dir(&self) -> PathBuf {
        self.root.join("context")
    }

    pub fn blobs_dir(&self) -> PathBuf {
        self.root.join("blobs")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn log_path(&self) -> PathBuf {
        self.logs_dir().join("tammad.jsonl")
    }

    /// The local IPC endpoint. On Unix this is `daemon.sock` inside the private root; on
    /// Windows it is a user-scoped Named Pipe name derived from the canonical root.
    pub fn socket_path(&self) -> PathBuf {
        #[cfg(windows)]
        {
            PathBuf::from(self.pipe_name())
        }
        #[cfg(not(windows))]
        {
            self.root.join("daemon.sock")
        }
    }

    /// Deterministic Named Pipe name: `\\.\pipe\tamma-<digest of canonical root>`. Pipe names
    /// are per-machine, so the owner-SID DACL (not the name) is the access boundary.
    pub fn pipe_name(&self) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(self.root.to_string_lossy().as_bytes());
        format!(r"\\.\pipe\tamma-{}", &hex::encode(digest)[..16])
    }

    /// Validates the Unix socket path fits `sun_path`.
    pub fn check_socket_path(&self) -> Result<(), CoreError> {
        let len = self.socket_path().as_os_str().len();
        if cfg!(unix) && len > MAX_UNIX_SOCKET_PATH {
            return Err(CoreError::StateRoot(format!(
                "socket path is {len} bytes; Unix sockets allow at most {MAX_UNIX_SOCKET_PATH}. \
                 Set {TAMMA_HOME_ENV} to a shorter directory."
            )));
        }
        Ok(())
    }
}

pub(crate) fn default_root() -> Result<PathBuf, CoreError> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .ok_or_else(|| {
            CoreError::StateRoot(format!(
                "cannot determine home directory; set {TAMMA_HOME_ENV}"
            ))
        })?;
    Ok(PathBuf::from(home).join(".tamma"))
}

#[cfg(unix)]
fn secure_dir(path: &Path) -> Result<(), CoreError> {
    use std::os::unix::fs::PermissionsExt;
    let meta = std::fs::metadata(path)?;
    if meta.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn secure_dir(_path: &Path) -> Result<(), CoreError> {
    // Windows inherits the per-user profile ACL; the daemon's pipe carries its own DACL.
    Ok(())
}

/// Environment variable that opts out of macOS TCC-protected `TMPDIR` sanitization when set to a
/// truthy value (`1`, `true`, `yes`, `on`). Use this when you have granted Tamma macOS TCC access
/// (such as Removable Volumes) and want `tammad` to keep an external or custom `TMPDIR`.
pub const KEEP_TMPDIR_ENV: &str = "TAMMA_KEEP_TMPDIR";

/// Internal handoff variable set by Tamma Desktop when it sanitizes a macOS TCC-protected
/// `TMPDIR` before spawning `tammad`, so `tammad` records the path-free notice in `tammad.jsonl`
/// even for Finder/Dock launches where Desktop's stderr is discarded.
pub const TMPDIR_REPLACED_SOURCE_ENV: &str = "TAMMA_TMPDIR_REPLACED_BY_DESKTOP";

/// Validates the closed replacement-source token carried by [`TMPDIR_REPLACED_SOURCE_ENV`].
pub fn parse_tmpdir_replacement_source(value: Option<&std::ffi::OsStr>) -> Option<&'static str> {
    match value.and_then(|v| v.to_str()) {
        Some("darwin_user_temp_dir") => Some("darwin_user_temp_dir"),
        Some("system_tmp") => Some("system_tmp"),
        _ => None,
    }
}

/// Returns `true` when `KEEP_TMPDIR_ENV` is explicitly enabled (`1`, `true`, `yes`, or `on`,
/// case-insensitive, whitespace trimmed).
pub fn keep_tmpdir_enabled(value: Option<&std::ffi::OsStr>) -> bool {
    value
        .and_then(|v| v.to_str())
        .map(str::trim)
        .is_some_and(|v| {
            v == "1"
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("yes")
                || v.eq_ignore_ascii_case("on")
        })
}

/// Lexically normalizes an absolute Unix path into lowercase path segments (resolving `.` and
/// `..` and stripping macOS's `/System/Volumes/Data` APFS firm-link prefix) without touching the
/// filesystem. Returns `None` for non-absolute paths.
fn lexical_unix_segments_lower(path: &Path) -> Option<Vec<String>> {
    use std::path::Component;
    let mut it = path.components();
    if !matches!(it.next(), Some(Component::RootDir)) {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    for c in it {
        match c {
            Component::CurDir | Component::RootDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(s) => parts.push(s.to_string_lossy().to_ascii_lowercase()),
            Component::Prefix(_) => return None,
        }
    }
    if parts.len() >= 3 && parts[0] == "system" && parts[1] == "volumes" && parts[2] == "data" {
        parts.drain(..3);
    }
    Some(parts)
}

/// Returns `true` when `tmpdir` lexically falls inside a macOS TCC-protected location where an
/// app-launched daemon without the corresponding TCC grant will hang indefinitely in `sandboxd`
/// (`kTCCServiceSystemPolicyRemovableVolumes`, `NetworkVolumes`, `DesktopFolder`,
/// `DocumentsFolder`, `DownloadsFolder`, or iCloud/CloudStorage).
///
/// Both `tmpdir` and `home` strip macOS's `/System/Volumes/Data` APFS data-volume alias prefix
/// lexically (for example `/System/Volumes/Data/Volumes/Big` normalizes to `/Volumes/Big`).
///
/// This check is purely lexical and **never** calls `stat`/`open`/`canonicalize` on `tmpdir`,
/// because touching a TCC-protected path on disk is itself what triggers the kernel block.
pub fn is_macos_tcc_protected_tmpdir(tmpdir: &Path, home: Option<&Path>) -> bool {
    let Some(parts) = lexical_unix_segments_lower(tmpdir) else {
        return false;
    };
    let effective: &[String] = match parts.first().map(String::as_str) {
        Some("private")
            if matches!(
                parts.get(1).map(String::as_str),
                Some("volumes" | "network")
            ) =>
        {
            &parts[1..]
        }
        _ => &parts[..],
    };
    if matches!(
        effective.first().map(String::as_str),
        Some("volumes" | "network")
    ) {
        return true;
    }
    if let Some(home_parts) = home.and_then(lexical_unix_segments_lower) {
        if !home_parts.is_empty() && effective.starts_with(&home_parts) {
            let rel = &effective[home_parts.len()..];
            if matches!(
                rel.first().map(String::as_str),
                Some("desktop" | "documents" | "downloads")
            ) {
                return true;
            }
            if rel.first().map(String::as_str) == Some("library")
                && matches!(
                    rel.get(1).map(String::as_str),
                    Some("cloudstorage" | "mobile documents")
                )
            {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_canonicalizers_finds_every_other_way_in() {
        let word = "canonicalize";
        let source = [
            format!("let a = tamma_core::paths::{word}(p)?;"),
            format!("let b = {word}(p)?;"),
            format!("let c = std::fs::{word}(p)?;"),
            format!("let d = p.{word}()?;"),
            format!("use std::fs::{word};"),
            format!("use std::fs::{{self, {word}}};"),
            "use std::fs::{".to_owned(),
            format!("    {word},"),
            "};".to_owned(),
            format!("let e = tokio::fs::{word}(p).await?;"),
            format!("// std::fs::{word} gives the other form"),
            format!("let f = {word}(p)?; // not p.{word}()"),
            "use std::fs::{self, File};".to_owned(),
            format!("let g = {word}(p)?;"),
        ]
        .join("\n");
        assert_eq!(other_canonicalizers(&source), [3, 4, 5, 6, 8, 10]);
        assert!(other_canonicalizers("").is_empty());
    }

    #[test]
    fn creates_private_root_and_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let root = StateRoot::open(&tmp.path().join("state")).unwrap();
        assert!(root.blobs_dir().is_dir());
        assert!(root.logs_dir().is_dir());
        assert!(root.db_path().ends_with("tamma.db"));
        assert_eq!(root.context_dir(), root.path().join("context"));
        assert!(!root.context_dir().exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(root.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[test]
    fn canonical_project_path_names_the_same_directory() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project folder");
        std::fs::create_dir(&project).unwrap();
        let canonical = canonicalize(project.join(".")).unwrap();
        assert_eq!(
            canonical,
            simplified(&std::fs::canonicalize(&project).unwrap())
        );
        assert_eq!(canonicalize(&canonical).unwrap(), canonical);
        assert!(canonical.is_dir());
    }

    #[cfg(windows)]
    #[test]
    fn plain_verbatim_drive_path_is_suitable_for_git() {
        assert_eq!(
            simplified(Path::new(r"\\?\C:\work tree\repo")),
            Path::new(r"C:\work tree\repo")
        );
    }

    #[test]
    fn rejects_relative_root() {
        assert!(StateRoot::open(Path::new("relative/state")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn aliases_resolve_to_one_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let alias = tmp.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let dotted = tmp.path().join("real/../real");
        let a = StateRoot::open(&real).unwrap();
        let b = StateRoot::open(&alias).unwrap();
        let c = StateRoot::open(&dotted).unwrap();
        assert_eq!(a, b);
        assert_eq!(a, c);
        assert_eq!(a.lock_path(), b.lock_path());
        assert_eq!(a.pipe_name(), c.pipe_name());
    }

    /// Inside a scope a resolved path keeps its answer; a missing one is looked at again; once
    /// the scope closes, the disk is read again.
    #[cfg(unix)]
    #[test]
    fn a_disk_scope_resolves_each_path_once() {
        let tmp = tempfile::tempdir().unwrap();
        let base = canonicalize(tmp.path()).unwrap();
        std::fs::create_dir(base.join("a")).unwrap();
        std::fs::create_dir(base.join("b")).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(base.join("a"), &link).unwrap();
        let missing = base.join("later");
        {
            let _scope = DiskScope::open();
            assert_eq!(canonicalize(&link).unwrap(), base.join("a"));
            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(base.join("b"), &link).unwrap();
            assert_eq!(
                canonicalize(&link).unwrap(),
                base.join("a"),
                "kept in the scope"
            );
            assert!(canonicalize(&missing).is_err());
            std::fs::create_dir(&missing).unwrap();
            assert_eq!(
                canonicalize(&missing).unwrap(),
                missing,
                "a miss is not kept"
            );
            let listable = || looked_once("listable", &base, || std::fs::read_dir(&base).is_ok());
            assert!(listable());
            let _inner = DiskScope::open();
            assert!(
                looked_once("listable", &base, || false),
                "kept in a nested scope"
            );
        }
        assert_eq!(
            canonicalize(&link).unwrap(),
            base.join("b"),
            "read again after"
        );
        assert!(
            !looked_once("listable", &base, || false),
            "looked again after"
        );
    }

    #[test]
    fn classifies_macos_tcc_protected_tmpdir_paths_lexically() {
        let home = Some(Path::new("/home/alice"));
        for protected in [
            "/Volumes/Big/tmp-exact-numbers",
            "/Volumes",
            "/volumes/big/tmp",
            "/private/Volumes/Big/tmp",
            "/System/Volumes/Data/Volumes/Big",
            "/System/Volumes/Data/Volumes/Big/tmp",
            "/system/volumes/data/private/Volumes/Big/tmp",
            "/System/Volumes/Data/Network/Servers/host/tmp",
            "/tmp/../Volumes/Big/tmp",
            "/Network/Servers/host/tmp",
            "/private/Network/tmp",
            "/home/alice/Desktop",
            "/home/alice/Desktop/tmp",
            "/home/alice/Documents/tmp",
            "/home/alice/Downloads/tmp",
            "/home/alice/Library/CloudStorage/iCloud/tmp",
            "/home/alice/Library/Mobile Documents/tmp",
            "/HOME/ALICE/DOWNLOADS/SUB",
            "/System/Volumes/Data/home/alice/Desktop/tmp",
            "/System/Volumes/Data/home/alice/Library/CloudStorage/Drive/tmp",
        ] {
            assert!(
                is_macos_tcc_protected_tmpdir(Path::new(protected), home),
                "expected {protected} to be classified as macOS TCC-protected"
            );
        }
        // Symmetric home alias: HOME itself carrying `/System/Volumes/Data`.
        assert!(is_macos_tcc_protected_tmpdir(
            Path::new("/home/alice/Desktop/tmp"),
            Some(Path::new("/System/Volumes/Data/home/alice"))
        ));
        for safe in [
            "/var/folders/5q/z045k8wj55l095xwpnkzqzgh0000gn/T/",
            "/private/var/folders/5q/abc/T",
            "/System/Volumes/Data/var/folders/5q/abc/T",
            "/System/Volumes/Data",
            "/tmp",
            "/private/tmp/tamma",
            "/home/alice/.tamma/tmp",
            "/home/alice/tmp",
            "/home/alice/DesktopExtra/tmp",
            "/home/bob/Desktop/tmp",
            "relative/Volumes/Big",
        ] {
            assert!(
                !is_macos_tcc_protected_tmpdir(Path::new(safe), home),
                "expected {safe} NOT to be classified as macOS TCC-protected"
            );
        }
    }

    #[test]
    fn parses_keep_tmpdir_opt_out_env() {
        use std::ffi::OsStr;
        for on in ["1", "true", "TRUE", "yes", "On", " 1 "] {
            assert!(
                keep_tmpdir_enabled(Some(OsStr::new(on))),
                "expected {on:?} to enable TAMMA_KEEP_TMPDIR"
            );
        }
        for off in ["", "0", "false", "no", "off", "random"] {
            assert!(
                !keep_tmpdir_enabled(Some(OsStr::new(off))),
                "expected {off:?} not to enable TAMMA_KEEP_TMPDIR"
            );
        }
        assert!(!keep_tmpdir_enabled(None));
    }

    #[test]
    fn validates_closed_tmpdir_replacement_source() {
        use std::ffi::OsStr;
        assert_eq!(
            parse_tmpdir_replacement_source(Some(OsStr::new("darwin_user_temp_dir"))),
            Some("darwin_user_temp_dir")
        );
        assert_eq!(
            parse_tmpdir_replacement_source(Some(OsStr::new("system_tmp"))),
            Some("system_tmp")
        );
        assert_eq!(
            parse_tmpdir_replacement_source(Some(OsStr::new("/var/folders/leaked"))),
            None
        );
        assert_eq!(parse_tmpdir_replacement_source(None), None);
    }
}
