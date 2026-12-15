//! Writing documents' files into a run's own worktree without ever leaving it. Every docs
//! writer (the spec flow's, and the flows built on it) goes through [`write_new`].
//!
//! * A path is relative and made of plain names only: no `..`, no root, no dot-folder or
//!   dot-file (`.git`, `.github`, `.tamma`, `.ssh`, …) and no Windows device name (`con`,
//!   `prn`, `aux`, `nul`, `com1`…`com9`, `lpt1`…`lpt9`, with or without an extension, in any
//!   case) ([`safe_relative`]).
//! * No part of the path may be a symbolic link: folders are created one at a time and each
//!   is checked with `symlink_metadata`, and the folder the file lands in must canonicalize to
//!   a place inside the canonical worktree.
//! * The file is created new (`create_new`, plus `O_NOFOLLOW` on Unix and the reparse-point
//!   flag on Windows), so an existing file or link is never followed or overwritten. The one
//!   exception is a file whose bytes are exactly what an earlier docs step recorded writing
//!   (`replaceable`): a re-run of the same flow may replace its own unchanged file.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

/// Why a file was not written. None of them names the path (errors reach events).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refused {
    /// Not a plain relative path (`..`, a root, a dot name or a device name).
    Unsafe,
    /// A part of the path is a symbolic link, or resolves outside the worktree.
    Outside,
    /// The file exists and Tamma did not write it as it is now.
    Exists,
    /// The file system refused.
    Io,
}

/// A Windows device name (`con`, `aux`, `com1`, …), whatever its case and extension: such a
/// file cannot be created on Windows and opens the device instead.
pub(crate) fn reserved_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches([' ', '.'])
        .to_ascii_lowercase();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || ["com", "lpt"].iter().any(|p| {
            stem.strip_prefix(p)
                .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit() && n != "0")
        })
}

/// A relative path of plain names that stays in the repository and out of its tool folders.
pub(crate) fn safe_relative(path: &str) -> bool {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.len() > 1024
        || trimmed.contains(['\\', ':', '\0'])
        || trimmed.starts_with('/')
    {
        return false;
    }
    Path::new(trimmed).components().all(|c| match c {
        Component::Normal(name) => name
            .to_str()
            .is_some_and(|n| !n.starts_with('.') && !n.trim().is_empty() && !reserved_name(n)),
        _ => false,
    })
}

fn no_follow(opts: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: open a link itself, never what it points to.
        opts.custom_flags(0x0020_0000);
    }
}

/// The folder `relative`'s parent, created one level at a time inside `root`, refusing any
/// link on the way and anything that resolves outside it.
fn folder(root: &Path, relative: &Path) -> Result<PathBuf, Refused> {
    let canonical_root = root.canonicalize().map_err(|_| Refused::Io)?;
    let mut at = canonical_root.clone();
    if let Some(parent) = relative.parent() {
        for part in parent.components() {
            at.push(part);
            match std::fs::symlink_metadata(&at) {
                Ok(meta) if meta.file_type().is_symlink() => return Err(Refused::Outside),
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return Err(Refused::Exists),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::create_dir(&at).map_err(|_| Refused::Io)?;
                    let made = std::fs::symlink_metadata(&at).map_err(|_| Refused::Io)?;
                    if made.file_type().is_symlink() || !made.is_dir() {
                        return Err(Refused::Outside);
                    }
                }
                Err(_) => return Err(Refused::Io),
            }
        }
    }
    let resolved = at.canonicalize().map_err(|_| Refused::Io)?;
    if !resolved.starts_with(&canonical_root) {
        return Err(Refused::Outside);
    }
    Ok(resolved)
}

/// Writes `content` to `relative` inside `root` as a new file (see the module docs). An
/// existing regular file is replaced only when `replaceable` accepts its current bytes.
pub(crate) fn write_new(
    root: &Path,
    relative: &str,
    content: &[u8],
    replaceable: impl Fn(&[u8]) -> bool,
) -> Result<(), Refused> {
    if !safe_relative(relative) {
        return Err(Refused::Unsafe);
    }
    let relative = Path::new(relative);
    let dir = folder(root, relative)?;
    let name = relative.file_name().ok_or(Refused::Unsafe)?;
    let target = dir.join(name);
    match std::fs::symlink_metadata(&target) {
        Ok(meta) if meta.file_type().is_symlink() => return Err(Refused::Outside),
        Ok(meta) if meta.is_file() => {
            let mut opts = OpenOptions::new();
            opts.read(true);
            no_follow(&mut opts);
            let mut current = Vec::new();
            opts.open(&target)
                .and_then(|mut f| f.read_to_end(&mut current))
                .map_err(|_| Refused::Io)?;
            if !replaceable(&current) {
                return Err(Refused::Exists);
            }
            std::fs::remove_file(&target).map_err(|_| Refused::Io)?;
        }
        Ok(_) => return Err(Refused::Exists),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(Refused::Io),
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    no_follow(&mut opts);
    let mut file: File = opts.open(&target).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => Refused::Exists,
        _ => Refused::Io,
    })?;
    file.write_all(content).map_err(|_| Refused::Io)?;
    file.sync_all().map_err(|_| Refused::Io)
}

/// The hex SHA-256 of a file's bytes, as docs steps record what they wrote.
pub(crate) fn digest(content: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(content))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names_are_reserved_in_any_case_and_with_any_extension() {
        for name in [
            "con",
            "CON",
            "Aux.md",
            "nul.txt",
            "prn",
            "com1",
            "COM9.md",
            "lpt1",
            "lpt9.tar.gz",
            "con .md",
        ] {
            assert!(reserved_name(name), "{name}");
        }
        for name in [
            "console",
            "com0",
            "com10",
            "lpt",
            "auxiliary.md",
            "invoice-export.md",
        ] {
            assert!(!reserved_name(name), "{name}");
        }
    }

    #[test]
    fn only_plain_relative_paths_outside_tool_folders_are_safe() {
        for ok in ["docs/epics", "docs/stories/a-1-b.md", "planning/epics/"] {
            assert!(safe_relative(ok), "{ok}");
        }
        for bad in [
            "",
            "/abs/epics",
            "../epics",
            "docs/../../x",
            ".github/workflows",
            "docs/.git/x",
            ".tamma/epics",
            ".ssh/epics",
            "docs/con.md",
            "docs/aux/x.md",
            "c:/epics",
            "docs\\epics",
        ] {
            assert!(!safe_relative(bad), "{bad}");
        }
    }

    #[test]
    fn a_new_file_is_written_and_an_existing_one_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_new(root, "docs/epics/a.md", b"one", |_| false).unwrap();
        assert_eq!(std::fs::read(root.join("docs/epics/a.md")).unwrap(), b"one");
        assert_eq!(
            write_new(root, "docs/epics/a.md", b"two", |_| false),
            Err(Refused::Exists)
        );
        assert_eq!(std::fs::read(root.join("docs/epics/a.md")).unwrap(), b"one");
        // Only the exact bytes recorded may be replaced.
        write_new(root, "docs/epics/a.md", b"two", |b| b == b"one").unwrap();
        assert_eq!(std::fs::read(root.join("docs/epics/a.md")).unwrap(), b"two");
        assert_eq!(
            write_new(root, ".github/x.md", b"x", |_| true),
            Err(Refused::Unsafe)
        );
        assert!(!root.join(".github").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_anywhere_on_the_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::os::unix::fs::symlink(outside.path(), root.join("docs")).unwrap();
        assert_eq!(
            write_new(root, "docs/epics/a.md", b"x", |_| true),
            Err(Refused::Outside)
        );
        std::fs::remove_file(root.join("docs")).unwrap();
        std::fs::create_dir_all(root.join("docs/epics")).unwrap();
        let victim = outside.path().join("victim.txt");
        std::fs::write(&victim, "ORIGINAL").unwrap();
        std::os::unix::fs::symlink(&victim, root.join("docs/epics/a.md")).unwrap();
        assert_eq!(
            write_new(root, "docs/epics/a.md", b"x", |_| true),
            Err(Refused::Outside)
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ORIGINAL");
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 1);
    }
}
